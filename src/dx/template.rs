//! Production Split-Run-Safe Template Engine for HWP / HWPX / HML documents.
//!
//! Designed for real-world Korean government forms, invoices, contracts, and enterprise
//! reports authored in Hancom Office — preserving original `CharShape`, `ParaShape`,
//! table borders, fills, column widths, headers/footers, and formulas.
//!
//! Capabilities:
//! - **Split-Run Placeholder Stitching**: Transparently stitches `{{customer.name}}`
//!   even when fragmented across 3–5 separate runs (`{{`, `customer`, `.name`, `}}`),
//!   preserving the starting run's `CharShape` formatting.
//! - **Full Expression & Pipe Filter Evaluator**: Dot-path lookup (`{{company.address.city}}`),
//!   array indexing (`{{items.0.title}}`), loop variables (`{{@index}}`, `{{@number}}`,
//!   `{{@first}}`, `{{@last}}`, `{{@total}}`), and chainable filters (`comma`, `number`,
//!   `currency`, `fixed`, `percent`, `upper`, `lower`, `trim`, `default`, `pad_left`,
//!   `join`, `length`, `date`).
//! - **Conditionals & Loops**: `{{#if}}` / `{{else if}}` / `{{else}}` / `{{/if}}`,
//!   `{{#unless}}` / `{{/unless}}`, and `{{#each}}` / `{{else}}` / `{{/each}}` across
//!   inline text, paragraph blocks, and table rows.
//! - **Dynamic Table Row Cloning & Formula Shifting**: Detects `{{#each rows}}` inside
//!   table rows (single- or multi-row bands), clones rows preserving exact borders/fills/widths,
//!   shifts relative cell formula references cleanly (`=B2*C2` -> `=B3*C3`, preserving `$B$1`),
//!   and automatically calls `recalculate_table_report` after binding.
//! - **Named Image Slot Replacement**: Binds `{{image:logo}}` (with optional `width=`, `height=`,
//!   `fit=contain|cover|stretch|native`) and matching placeholder `PictureObject.alt_text`
//!   directly into `DocInfo.bin_data` with deduplication and intrinsic aspect-ratio fitting.

use crate::document_core::table_calc::{FormulaClock, recalculate_table_with_clock};
use crate::dx::diagnostics::{
    DiagnosticCode, DiagnosticSpan, HwpDiagnostic, RelatedSpan, did_you_mean,
    suggest_template_filter,
};
use crate::error::{Hwp2xError, Result};
use crate::model::{
    BinDataItem, Document, FieldKind, InlineControl, Paragraph, PictureObject, Run, Table,
    TableRow, TextWrapMode,
};
use crate::units::HwpUnit;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Aspect-ratio fit policy when binding images into template slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageSlotFit {
    /// Preserves intrinsic aspect ratio within the target bounding box.
    #[default]
    Contain,
    /// Fills the target bounding box while preserving aspect ratio.
    Cover,
    /// Stretches to fill the exact target width and height.
    Stretch,
    /// Uses the image's intrinsic pixel dimensions at 96 DPI.
    Native,
}

/// Internal alias for [`ImageSlotFit`].
#[allow(dead_code)]
pub(crate) type ImageFitMode = ImageSlotFit;

impl ImageSlotFit {
    pub fn parse_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "contain" => Some(Self::Contain),
            "cover" => Some(Self::Cover),
            "stretch" | "fill" => Some(Self::Stretch),
            "native" | "original" => Some(Self::Native),
            _ => None,
        }
    }
}

/// Structured image payload helper for template image slots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateImage {
    pub bytes: Vec<u8>,
    pub ext: String,
    pub fit: ImageSlotFit,
    pub width_hu: Option<i32>,
    pub height_hu: Option<i32>,
    pub alt_text: Option<String>,
}

impl TemplateImage {
    pub fn new(bytes: Vec<u8>, ext: impl Into<String>, fit: ImageSlotFit) -> Self {
        Self {
            bytes,
            ext: ext.into().trim_start_matches('.').to_ascii_lowercase(),
            fit,
            width_hu: None,
            height_hu: None,
            alt_text: None,
        }
    }
}

/// Dynamic JSON-compatible + binary image value stored inside [`TemplateContext`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TemplateValue {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<TemplateValue>),
    Object(BTreeMap<String, TemplateValue>),
    Image {
        bytes: Vec<u8>,
        ext: String,
        fit: ImageSlotFit,
    },
}

impl TemplateValue {
    /// Creates a [`TemplateValue::Image`] value.
    pub fn image(bytes: Vec<u8>, ext: impl Into<String>, fit: ImageSlotFit) -> Self {
        Self::Image {
            bytes,
            ext: ext.into().trim_start_matches('.').to_ascii_lowercase(),
            fit,
        }
    }

    /// Evaluates template truthiness (`Null`, `Bool(false)`, `Number(0.0)`, empty `String`,
    /// empty `Array`, and empty `Object` are falsy; all other values are truthy).
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Number(n) => !n.is_nan() && n.abs() > 1e-12,
            Self::String(s) => !s.is_empty(),
            Self::Array(arr) => !arr.is_empty(),
            Self::Object(map) => !map.is_empty(),
            Self::Image { bytes, .. } => !bytes.is_empty(),
        }
    }

    /// Returns numeric representation if this value is a number or numeric string.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Number(n) => Some(*n),
            Self::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            Self::String(s) => s.trim().replace(',', "").parse::<f64>().ok(),
            _ => None,
        }
    }

    /// Converts this value into its canonical display string.
    pub fn to_display_string(&self) -> String {
        match self {
            Self::Null => String::new(),
            Self::Bool(b) => if *b { "true" } else { "false" }.to_string(),
            Self::Number(n) => format_plain_number(*n),
            Self::String(s) => s.clone(),
            Self::Array(arr) => arr
                .iter()
                .map(Self::to_display_string)
                .collect::<Vec<_>>()
                .join(", "),
            Self::Object(map) => serde_json::to_string(map).unwrap_or_default(),
            Self::Image { ext, .. } => format!("[image:{ext}]"),
        }
    }

    /// Looks up a child segment (map key or array index).
    pub fn get_segment(&self, segment: &str) -> Option<&Self> {
        match self {
            Self::Object(map) => map.get(segment),
            Self::Array(arr) => segment.parse::<usize>().ok().and_then(|idx| arr.get(idx)),
            _ => None,
        }
    }
}

impl From<bool> for TemplateValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for TemplateValue {
    fn from(v: i64) -> Self {
        Self::Number(v as f64)
    }
}

impl From<i32> for TemplateValue {
    fn from(v: i32) -> Self {
        Self::Number(f64::from(v))
    }
}

impl From<usize> for TemplateValue {
    fn from(v: usize) -> Self {
        Self::Number(v as f64)
    }
}

impl From<f64> for TemplateValue {
    fn from(v: f64) -> Self {
        Self::Number(v)
    }
}

impl From<&str> for TemplateValue {
    fn from(v: &str) -> Self {
        Self::String(v.to_string())
    }
}

impl From<String> for TemplateValue {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}

impl<T: Into<TemplateValue>> From<Vec<T>> for TemplateValue {
    fn from(v: Vec<T>) -> Self {
        Self::Array(v.into_iter().map(Into::into).collect())
    }
}

impl From<BTreeMap<String, TemplateValue>> for TemplateValue {
    fn from(v: BTreeMap<String, TemplateValue>) -> Self {
        Self::Object(v)
    }
}

impl From<TemplateImage> for TemplateValue {
    fn from(img: TemplateImage) -> Self {
        Self::Image {
            bytes: img.bytes,
            ext: img.ext,
            fit: img.fit,
        }
    }
}

impl From<serde_json::Value> for TemplateValue {
    fn from(value: serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(b) => Self::Bool(b),
            serde_json::Value::Number(n) => Self::Number(n.as_f64().unwrap_or(0.0)),
            serde_json::Value::String(s) => Self::String(s),
            serde_json::Value::Array(arr) => Self::Array(arr.into_iter().map(Self::from).collect()),
            serde_json::Value::Object(obj) => {
                let mut map = BTreeMap::new();
                for (k, v) in obj {
                    map.insert(k, Self::from(v));
                }
                Self::Object(map)
            }
        }
    }
}

/// Root data context passed to [`TemplateEngine`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TemplateContext {
    pub values: BTreeMap<String, TemplateValue>,
}

impl TemplateContext {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fluent builder setter for any value convertible into [`TemplateValue`].
    pub fn set(mut self, key: impl Into<String>, value: impl Into<TemplateValue>) -> Self {
        self.values.insert(key.into(), value.into());
        self
    }

    /// Mutable setter for inserting a key-value pair.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<TemplateValue>) -> &mut Self {
        self.values.insert(key.into(), value.into());
        self
    }

    /// Fluent builder setter for a named image slot.
    pub fn set_image(
        mut self,
        key: impl Into<String>,
        bytes: Vec<u8>,
        ext: impl Into<String>,
        fit: ImageSlotFit,
    ) -> Self {
        self.values
            .insert(key.into(), TemplateValue::image(bytes, ext, fit));
        self
    }

    /// Builds a [`TemplateContext`] from a JSON object [`serde_json::Value`].
    pub fn from_json(value: serde_json::Value) -> Result<Self> {
        match value {
            serde_json::Value::Object(obj) => {
                let mut values = BTreeMap::new();
                for (k, v) in obj {
                    values.insert(k, TemplateValue::from(v));
                }
                Ok(Self { values })
            }
            _ => Err(Hwp2xError::Command(
                "TemplateContext::from_json requires a JSON object at top level".to_string(),
            )),
        }
    }

    /// Parses a JSON object string directly into a [`TemplateContext`].
    pub fn from_json_str(json: &str) -> Result<Self> {
        let val: serde_json::Value = serde_json::from_str(json)?;
        Self::from_json(val)
    }

    /// Resolves a dotted key path (e.g. `"company.address.city"` or `"items.0.name"`).
    pub fn resolve_path(&self, path: &str) -> Option<&TemplateValue> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut segments = trimmed.split('.');
        let first = segments.next()?;
        let mut cur = self.values.get(first)?;
        for seg in segments {
            cur = cur.get_segment(seg)?;
        }
        Some(cur)
    }

    /// Flattens all top-level and nested object keys (e.g. `company.address.city`)
    /// for `did_you_mean` suggestions on unresolved placeholders.
    pub fn all_keys(&self) -> Vec<String> {
        let mut out = Vec::new();
        collect_keys_from_map("", &self.values, &mut out);
        out
    }
}

fn collect_keys_from_map(
    prefix: &str,
    map: &BTreeMap<String, TemplateValue>,
    out: &mut Vec<String>,
) {
    for (k, v) in map {
        let full = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        out.push(full.clone());
        if let TemplateValue::Object(inner) = v {
            collect_keys_from_map(&full, inner, out);
        }
    }
}

/// Policy for handling placeholders missing from [`TemplateContext`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MissingVarPolicy {
    /// Return an error (`HWP2X-E401`) with `did_you_mean` suggestions.
    Error,
    /// Leave the original `{{placeholder}}` text untouched and record a warning (`HWP2X-W006`).
    #[default]
    KeepLiteral,
    /// Replace unresolved placeholders with an empty string `""` and record a warning (`HWP2X-W006`).
    EmptyString,
}

/// Execution options for [`TemplateEngine`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateOptions {
    /// When `true`, forces [`MissingVarPolicy::Error`] and returns `Err` if any error diagnostics occur.
    pub strict_mode: bool,
    /// Policy when `strict_mode` is `false`.
    pub missing_var_policy: MissingVarPolicy,
    /// Automatically recalculate all table formulas after binding & row cloning (default: `true`).
    pub recalculate_formulas: bool,
    /// Bind matching `ClickHere` / `MailMerge` `FieldControl`s from context (default: `true`).
    pub bind_click_here_fields: bool,
    /// Default target box width (mm) for `{{image:slot}}` when no explicit width or cell box is present.
    pub default_image_width_mm: f64,
    /// Default target box height (mm) for `{{image:slot}}` when no explicit height is present.
    pub default_image_height_mm: f64,
    /// Optional deterministic clock injected into formula recalculation (`TODAY`/`NOW`).
    pub formula_clock: Option<FormulaClock>,
}

impl Default for TemplateOptions {
    fn default() -> Self {
        Self {
            strict_mode: false,
            missing_var_policy: MissingVarPolicy::KeepLiteral,
            recalculate_formulas: true,
            bind_click_here_fields: true,
            default_image_width_mm: 40.0,
            default_image_height_mm: 30.0,
            formula_clock: None,
        }
    }
}

impl TemplateOptions {
    pub fn strict() -> Self {
        Self {
            strict_mode: true,
            missing_var_policy: MissingVarPolicy::Error,
            ..Self::default()
        }
    }

    fn effective_missing_policy(&self) -> MissingVarPolicy {
        if self.strict_mode {
            MissingVarPolicy::Error
        } else {
            self.missing_var_policy
        }
    }
}

/// Dry-run schema extracted from a document template via [`TemplateEngine::inspect`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateSchema {
    pub variables: Vec<String>,
    pub loops: Vec<String>,
    pub conditionals: Vec<String>,
    pub image_slots: Vec<String>,
    pub click_here_fields: Vec<String>,
}

/// Detailed execution report returned by [`TemplateEngine::render`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TemplateReport {
    pub replaced_keys: Vec<String>,
    pub variables_bound: usize,
    pub cloned_rows: usize,
    pub blocks_repeated: usize,
    pub replaced_images: usize,
    pub recalculated_formulas: usize,
    pub fields_bound: usize,
    pub unresolved_placeholders: Vec<String>,
    pub diagnostics: Vec<HwpDiagnostic>,
}

impl TemplateReport {
    /// Returns `true` if any diagnostic has `Error` severity.
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == crate::dx::diagnostics::DiagnosticSeverity::Error)
    }
}

/// Production split-run-safe template engine operating directly on canonical [`Document`] IR.
pub struct TemplateEngine;

impl TemplateEngine {
    /// Renders `doc` in-place using `ctx` and default [`TemplateOptions`].
    pub fn render(doc: &mut Document, ctx: &TemplateContext) -> Result<TemplateReport> {
        Self::render_with_options(doc, ctx, &TemplateOptions::default())
    }

    /// Renders `doc` in-place using `ctx` and explicit [`TemplateOptions`].
    pub fn render_with_options(
        doc: &mut Document,
        ctx: &TemplateContext,
        opts: &TemplateOptions,
    ) -> Result<TemplateReport> {
        let mut runner = TemplateRunner {
            opts,
            report: TemplateReport::default(),
            replaced_key_set: BTreeSet::new(),
            unresolved_set: BTreeSet::new(),
        };

        let root_scope = EvalScope::root(ctx);
        let mut bin_data = std::mem::take(&mut doc.doc_info.bin_data);

        for sec_idx in 0..doc.sections.len() {
            let mut paragraphs = std::mem::take(&mut doc.sections[sec_idx].paragraphs);
            paragraphs = runner.process_paragraph_list(
                paragraphs,
                &root_scope,
                &mut bin_data,
                Some(sec_idx),
                None,
            );
            doc.sections[sec_idx].paragraphs = paragraphs;

            for hdr in &mut doc.sections[sec_idx].headers {
                let ps = std::mem::take(&mut hdr.paragraphs);
                hdr.paragraphs = runner.process_paragraph_list(
                    ps,
                    &root_scope,
                    &mut bin_data,
                    Some(sec_idx),
                    None,
                );
            }
            for ftr in &mut doc.sections[sec_idx].footers {
                let ps = std::mem::take(&mut ftr.paragraphs);
                ftr.paragraphs = runner.process_paragraph_list(
                    ps,
                    &root_scope,
                    &mut bin_data,
                    Some(sec_idx),
                    None,
                );
            }
            for mp in &mut doc.sections[sec_idx].master_pages {
                let ps = std::mem::take(&mut mp.paragraphs);
                mp.paragraphs = runner.process_paragraph_list(
                    ps,
                    &root_scope,
                    &mut bin_data,
                    Some(sec_idx),
                    None,
                );
            }
        }

        doc.doc_info.bin_data = bin_data;

        if opts.recalculate_formulas {
            let clock = opts.formula_clock.unwrap_or_default();
            for sec in &mut doc.sections {
                recalc_tables_in_paragraphs(&mut sec.paragraphs, clock, &mut runner.report)?;
                for h in &mut sec.headers {
                    recalc_tables_in_paragraphs(&mut h.paragraphs, clock, &mut runner.report)?;
                }
                for f in &mut sec.footers {
                    recalc_tables_in_paragraphs(&mut f.paragraphs, clock, &mut runner.report)?;
                }
                for mp in &mut sec.master_pages {
                    recalc_tables_in_paragraphs(&mut mp.paragraphs, clock, &mut runner.report)?;
                }
            }
        }

        runner.report.replaced_keys = runner.replaced_key_set.into_iter().collect();
        runner.report.unresolved_placeholders = runner.unresolved_set.into_iter().collect();

        if opts.strict_mode && runner.report.has_errors() {
            let summary = runner
                .report
                .diagnostics
                .iter()
                .filter(|d| d.severity == crate::dx::diagnostics::DiagnosticSeverity::Error)
                .map(|d| format!("[{}] {}", d.code, d.message_en))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(Hwp2xError::Command(format!(
                "Template strict mode failed: {summary}"
            )));
        }

        Ok(runner.report)
    }

    /// Dry-run inspection discovering all variables, loops, conditionals, image slots,
    /// and ClickHere fields inside `doc` without mutating it.
    pub fn inspect(doc: &Document) -> TemplateSchema {
        let mut vars = BTreeSet::new();
        let mut loops = BTreeSet::new();
        let mut conds = BTreeSet::new();
        let mut imgs = BTreeSet::new();
        let mut fields = BTreeSet::new();

        for sec in &doc.sections {
            inspect_paragraphs(
                &sec.paragraphs,
                &mut vars,
                &mut loops,
                &mut conds,
                &mut imgs,
                &mut fields,
            );
            for h in &sec.headers {
                inspect_paragraphs(
                    &h.paragraphs,
                    &mut vars,
                    &mut loops,
                    &mut conds,
                    &mut imgs,
                    &mut fields,
                );
            }
            for f in &sec.footers {
                inspect_paragraphs(
                    &f.paragraphs,
                    &mut vars,
                    &mut loops,
                    &mut conds,
                    &mut imgs,
                    &mut fields,
                );
            }
            for mp in &sec.master_pages {
                inspect_paragraphs(
                    &mp.paragraphs,
                    &mut vars,
                    &mut loops,
                    &mut conds,
                    &mut imgs,
                    &mut fields,
                );
            }
        }

        TemplateSchema {
            variables: vars.into_iter().collect(),
            loops: loops.into_iter().collect(),
            conditionals: conds.into_iter().collect(),
            image_slots: imgs.into_iter().collect(),
            click_here_fields: fields.into_iter().collect(),
        }
    }
}

fn inspect_paragraphs(
    paragraphs: &[Paragraph],
    vars: &mut BTreeSet<String>,
    loops: &mut BTreeSet<String>,
    conds: &mut BTreeSet<String>,
    imgs: &mut BTreeSet<String>,
    fields: &mut BTreeSet<String>,
) {
    for p in paragraphs {
        let text = concat_text_runs(p);
        for tok in scan_tokens(&text) {
            match parse_tag(tok.inner) {
                TagKind::EachStart(expr) => {
                    loops.insert(expr.to_string());
                }
                TagKind::IfStart(expr) | TagKind::ElseIf(expr) | TagKind::UnlessStart(expr) => {
                    conds.insert(expr.to_string());
                }
                TagKind::Image(spec) => {
                    imgs.insert(spec.slot);
                }
                TagKind::Expr(raw) => {
                    let base = raw.split('|').next().unwrap_or("").trim();
                    if !base.is_empty() && !base.starts_with('@') && base != "this" && base != "." {
                        vars.insert(base.to_string());
                    }
                }
                TagKind::Else | TagKind::IfEnd | TagKind::UnlessEnd | TagKind::EachEnd => {}
            }
        }
        for run in &p.runs {
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Field(f) => {
                        if matches!(f.kind, FieldKind::ClickHere) && !f.name.is_empty() {
                            fields.insert(f.name.clone());
                        }
                    }
                    InlineControl::Picture(pic) => {
                        if let Some(slot) = extract_image_slot_from_alt(&pic.alt_text) {
                            imgs.insert(slot);
                        }
                    }
                    InlineControl::Table(tbl) => {
                        for row in &tbl.rows {
                            for cell in &row.cells {
                                inspect_paragraphs(
                                    &cell.paragraphs,
                                    vars,
                                    loops,
                                    conds,
                                    imgs,
                                    fields,
                                );
                            }
                        }
                    }
                    InlineControl::TextBox(tb) => {
                        inspect_paragraphs(&tb.paragraphs, vars, loops, conds, imgs, fields);
                    }
                    InlineControl::Shape(sh) => {
                        inspect_paragraphs(&sh.paragraphs, vars, loops, conds, imgs, fields);
                    }
                    InlineControl::Footnote(fn_obj) => {
                        inspect_paragraphs(&fn_obj.paragraphs, vars, loops, conds, imgs, fields);
                    }
                    _ => {}
                }
            }
        }
    }
}

// ===========================================================================
// Evaluation Scope Stack (Root + Nested Loop Frames)
// ===========================================================================

#[derive(Debug, Clone)]
struct LoopFrame {
    item: TemplateValue,
    index: usize,
    total: usize,
}

#[derive(Debug, Clone)]
struct EvalScope<'a> {
    root: &'a TemplateContext,
    frames: Vec<LoopFrame>,
}

impl<'a> EvalScope<'a> {
    fn root(ctx: &'a TemplateContext) -> Self {
        Self {
            root: ctx,
            frames: Vec::new(),
        }
    }

    fn push_loop(&self, item: TemplateValue, index: usize, total: usize) -> Self {
        let mut next = self.clone();
        next.frames.push(LoopFrame { item, index, total });
        next
    }

    fn resolve(&self, path: &str) -> Option<TemplateValue> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return None;
        }

        // Handle explicit parent-scope prefix `../`
        if let Some(stripped) = trimmed.strip_prefix("../") {
            let mut parent = self.clone();
            parent.frames.pop();
            return parent.resolve(stripped);
        }

        // Loop meta-variables from innermost frame
        if let Some(frame) = self.frames.last() {
            match trimmed {
                "@index" => return Some(TemplateValue::Number(frame.index as f64)),
                "@number" => return Some(TemplateValue::Number((frame.index + 1) as f64)),
                "@first" => return Some(TemplateValue::Bool(frame.index == 0)),
                "@last" => return Some(TemplateValue::Bool(frame.index + 1 == frame.total)),
                "@total" => return Some(TemplateValue::Number(frame.total as f64)),
                "this" | "." => return Some(frame.item.clone()),
                _ => {}
            }
        }

        // Search frames innermost -> outermost
        for frame in self.frames.iter().rev() {
            let lookup = trimmed.strip_prefix("this.").unwrap_or(trimmed);
            let mut segs = lookup.split('.');
            if let Some(first) = segs.next()
                && let Some(mut cur) = frame.item.get_segment(first)
            {
                let mut ok = true;
                for seg in segs {
                    if let Some(next) = cur.get_segment(seg) {
                        cur = next;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return Some(cur.clone());
                }
            }
        }

        // Fallback to root context
        self.root.resolve_path(trimmed).cloned()
    }

    /// Collects all reachable candidate keys for `did_you_mean`.
    fn all_candidate_keys(&self) -> Vec<String> {
        let mut keys = self.root.all_keys();
        for frame in &self.frames {
            if let TemplateValue::Object(map) = &frame.item {
                collect_keys_from_map("", map, &mut keys);
            }
            keys.extend([
                "@index".to_string(),
                "@number".to_string(),
                "@first".to_string(),
                "@last".to_string(),
                "@total".to_string(),
                "this".to_string(),
            ]);
        }
        keys
    }
}

// ===========================================================================
// Token Scanner & Tag Parser
// ===========================================================================

#[derive(Debug, Clone, Copy)]
struct RawToken<'a> {
    start: usize,
    end: usize,
    inner: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
struct ImageTagSpec {
    slot: String,
    width_mm: Option<f64>,
    height_mm: Option<f64>,
    fit: Option<ImageSlotFit>,
}

#[derive(Debug, Clone, PartialEq)]
enum TagKind<'a> {
    IfStart(&'a str),
    UnlessStart(&'a str),
    ElseIf(&'a str),
    Else,
    IfEnd,
    UnlessEnd,
    EachStart(&'a str),
    EachEnd,
    Image(ImageTagSpec),
    Expr(&'a str),
}

fn scan_tokens(text: &str) -> Vec<RawToken<'_>> {
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'{' && bytes[i + 1] == b'{' {
            let content_start = i + 2;
            if let Some(rel_end) = text[content_start..].find("}}") {
                let end = content_start + rel_end + 2;
                let inner = text[content_start..content_start + rel_end].trim();
                tokens.push(RawToken {
                    start: i,
                    end,
                    inner,
                });
                i = end;
                continue;
            } else {
                break;
            }
        }
        i += 1;
    }
    tokens
}

fn parse_tag(inner: &str) -> TagKind<'_> {
    let s = inner.trim();
    if let Some(rest) = s.strip_prefix("#if")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return TagKind::IfStart(rest.trim());
    }
    if let Some(rest) = s.strip_prefix("#unless")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return TagKind::UnlessStart(rest.trim());
    }
    if let Some(rest) = s.strip_prefix("else if")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return TagKind::ElseIf(rest.trim());
    }
    if s == "else" {
        return TagKind::Else;
    }
    if s == "/if" {
        return TagKind::IfEnd;
    }
    if s == "/unless" {
        return TagKind::UnlessEnd;
    }
    if let Some(rest) = s.strip_prefix("#each")
        && (rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        return TagKind::EachStart(rest.trim());
    }
    if s == "/each" {
        return TagKind::EachEnd;
    }
    if let Some(rest) = s.strip_prefix("image:") {
        return TagKind::Image(parse_image_tag_spec(rest.trim()));
    }
    TagKind::Expr(s)
}

fn parse_image_tag_spec(rest: &str) -> ImageTagSpec {
    let mut parts = rest.split_whitespace();
    let slot = parts.next().unwrap_or("").trim().to_string();
    let mut width_mm = None;
    let mut height_mm = None;
    let mut fit = None;

    for kv in parts {
        if let Some((k, v)) = kv.split_once('=') {
            let v_clean = v.trim().trim_matches(|c| c == '"' || c == '\'');
            match k.trim().to_ascii_lowercase().as_str() {
                "width" | "w" => width_mm = parse_length_mm(v_clean),
                "height" | "h" => height_mm = parse_length_mm(v_clean),
                "fit" => fit = ImageSlotFit::parse_str(v_clean),
                _ => {}
            }
        }
    }

    ImageTagSpec {
        slot,
        width_mm,
        height_mm,
        fit,
    }
}

fn parse_length_mm(raw: &str) -> Option<f64> {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(mm) = lower.strip_suffix("mm") {
        mm.trim().parse::<f64>().ok()
    } else if let Some(cm) = lower.strip_suffix("cm") {
        cm.trim().parse::<f64>().ok().map(|v| v * 10.0)
    } else if let Some(pt) = lower.strip_suffix("pt") {
        pt.trim().parse::<f64>().ok().map(|v| v * 25.4 / 72.0)
    } else if let Some(px) = lower.strip_suffix("px") {
        px.trim().parse::<f64>().ok().map(|v| v * 25.4 / 96.0)
    } else {
        lower.parse::<f64>().ok()
    }
}

fn extract_image_slot_from_alt(alt: &str) -> Option<String> {
    let trimmed = alt.trim();
    if let Some(inner) = trimmed
        .strip_prefix("{{")
        .and_then(|s| s.strip_suffix("}}"))
        && let Some(rest) = inner.trim().strip_prefix("image:")
    {
        let slot = rest.split_whitespace().next().unwrap_or("").trim();
        if !slot.is_empty() {
            return Some(slot.to_string());
        }
    }
    None
}

fn concat_text_runs(p: &Paragraph) -> String {
    let mut out = String::new();
    for run in &p.runs {
        if run.control.is_none() {
            out.push_str(&run.text);
        }
    }
    out
}

/// Returns the standalone block tag if the entire paragraph's text consists solely of a single `{{...}}` tag
/// (with no controls).
fn standalone_block_tag(p: &Paragraph) -> Option<String> {
    if p.runs.iter().any(|r| r.control.is_some()) {
        return None;
    }
    let full = concat_text_runs(p);
    let trimmed = full.trim();
    if !trimmed.starts_with("{{") || !trimmed.ends_with("}}") {
        return None;
    }
    let tokens = scan_tokens(trimmed);
    if tokens.len() == 1 && tokens[0].start == 0 && tokens[0].end == trimmed.len() {
        let inner = tokens[0].inner;
        match parse_tag(inner) {
            TagKind::IfStart(_)
            | TagKind::UnlessStart(_)
            | TagKind::ElseIf(_)
            | TagKind::Else
            | TagKind::IfEnd
            | TagKind::UnlessEnd
            | TagKind::EachStart(_)
            | TagKind::EachEnd => Some(inner.to_string()),
            _ => None,
        }
    } else {
        None
    }
}

// ===========================================================================
// Condition Expression Evaluator (`==`, `!=`, `<`, `<=`, `>`, `>=`, `&&`, `||`, `!`)
// ===========================================================================

fn eval_condition(expr: &str, scope: &EvalScope<'_>) -> bool {
    let expr = expr.trim();
    if expr.is_empty() {
        return false;
    }

    // Lowest precedence: `||`
    if let Some((lhs, rhs)) = split_logical_op(expr, "||") {
        return eval_condition(lhs, scope) || eval_condition(rhs, scope);
    }

    // Next precedence: `&&`
    if let Some((lhs, rhs)) = split_logical_op(expr, "&&") {
        return eval_condition(lhs, scope) && eval_condition(rhs, scope);
    }

    // Strip outer balanced parentheses
    if expr.starts_with('(') && expr.ends_with(')') && parens_wrap_entire(expr) {
        return eval_condition(&expr[1..expr.len() - 1], scope);
    }

    // Unary `!`
    if let Some(rest) = expr.strip_prefix('!') {
        return !eval_condition(rest, scope);
    }

    // Comparison operators
    for op in ["==", "!=", "<=", ">=", "<", ">"] {
        if let Some((lhs, rhs)) = split_comparison_op(expr, op) {
            let lv = eval_atom(lhs.trim(), scope);
            let rv = eval_atom(rhs.trim(), scope);
            return compare_values(&lv, &rv, op);
        }
    }

    // Bare variable / literal truthiness
    eval_atom(expr, scope).is_truthy()
}

fn parens_wrap_entire(s: &str) -> bool {
    let mut depth = 0i32;
    let mut in_quote: Option<char> = None;
    for (idx, ch) in s.char_indices() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && idx + ch.len_utf8() < s.len() {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

fn split_logical_op<'a>(expr: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = expr.as_bytes();
    let op_bytes = op.as_bytes();
    let mut depth = 0i32;
    let mut in_quote: Option<u8> = None;
    let mut i = 0;
    while i + op_bytes.len() <= bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
        } else if depth == 0 && &bytes[i..i + op_bytes.len()] == op_bytes {
            return Some((&expr[..i], &expr[i + op_bytes.len()..]));
        }
        i += 1;
    }
    None
}

fn split_comparison_op<'a>(expr: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = expr.as_bytes();
    let op_bytes = op.as_bytes();
    let mut depth = 0i32;
    let mut in_quote: Option<u8> = None;
    let mut i = 0;
    while i + op_bytes.len() <= bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
        } else if depth == 0 && &bytes[i..i + op_bytes.len()] == op_bytes {
            // Avoid matching `<` inside `<=` or `>` inside `>=`
            if op.len() == 1 && i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                i += 2;
                continue;
            }
            if op.len() == 1
                && i > 0
                && (bytes[i - 1] == b'<'
                    || bytes[i - 1] == b'>'
                    || bytes[i - 1] == b'!'
                    || bytes[i - 1] == b'=')
            {
                i += 1;
                continue;
            }
            return Some((&expr[..i], &expr[i + op_bytes.len()..]));
        }
        i += 1;
    }
    None
}

fn eval_atom(atom: &str, scope: &EvalScope<'_>) -> TemplateValue {
    let s = atom.trim();
    if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
        || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
    {
        return TemplateValue::String(s[1..s.len() - 1].to_string());
    }
    match s {
        "true" => return TemplateValue::Bool(true),
        "false" => return TemplateValue::Bool(false),
        "null" => return TemplateValue::Null,
        _ => {}
    }
    if let Ok(n) = s.parse::<f64>() {
        return TemplateValue::Number(n);
    }
    scope.resolve(s).unwrap_or(TemplateValue::Null)
}

fn compare_values(lhs: &TemplateValue, rhs: &TemplateValue, op: &str) -> bool {
    if let (Some(a), Some(b)) = (lhs.as_f64(), rhs.as_f64()) {
        return match op {
            "==" => (a - b).abs() <= 1e-9,
            "!=" => (a - b).abs() > 1e-9,
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            ">=" => a >= b,
            _ => false,
        };
    }
    let ls = lhs.to_display_string();
    let rs = rhs.to_display_string();
    match op {
        "==" => ls == rs,
        "!=" => ls != rs,
        "<" => ls < rs,
        "<=" => ls <= rs,
        ">" => ls > rs,
        ">=" => ls >= rs,
        _ => false,
    }
}

// ===========================================================================
// Pipe Filters (`comma`, `number`, `currency`, `fixed`, `percent`, `upper`, `lower`,
// `trim`, `default`, `pad_left`, `join`, `length`, `date`)
// ===========================================================================

fn split_pipeline(expr: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let bytes = expr.as_bytes();
    let mut in_quote: Option<u8> = None;
    let mut paren_depth = 0i32;
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
        } else if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            paren_depth -= 1;
        } else if b == b'|' && paren_depth == 0 {
            parts.push(expr[start..i].trim());
            start = i + 1;
        }
        i += 1;
    }
    parts.push(expr[start..].trim());
    parts
}

/// Parses either `filter:arg1,arg2` or `filter(arg1, arg2)` or bare `filter`.
fn parse_filter_call(raw: &str) -> (&str, Vec<String>) {
    let s = raw.trim();
    if let Some(open) = s.find('(')
        && s.ends_with(')')
    {
        let name = s[..open].trim();
        let arg_str = &s[open + 1..s.len() - 1];
        return (name, parse_filter_args(arg_str));
    }
    if let Some((name, arg_str)) = s.split_once(':') {
        return (name.trim(), parse_filter_args(arg_str));
    }
    (s, Vec::new())
}

fn parse_filter_args(arg_str: &str) -> Vec<String> {
    let trimmed = arg_str.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut was_quoted = false;

    for ch in trimmed.chars() {
        if let Some(q) = in_quote {
            if ch == q {
                in_quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_quote = Some(ch);
                was_quoted = true;
            }
            ',' => {
                let pushed = if was_quoted {
                    std::mem::take(&mut cur)
                } else {
                    std::mem::take(&mut cur).trim().to_string()
                };
                args.push(pushed);
                was_quoted = false;
            }
            _ => cur.push(ch),
        }
    }
    let final_arg = if was_quoted {
        cur
    } else {
        cur.trim().to_string()
    };
    args.push(final_arg);
    args
}

fn apply_filter(
    val: Option<TemplateValue>,
    filter_name: &str,
    args: &[String],
    span: DiagnosticSpan,
    diagnostics: &mut Vec<HwpDiagnostic>,
) -> Option<TemplateValue> {
    let name_lower = filter_name.to_ascii_lowercase();
    match name_lower.as_str() {
        "default" => {
            let fallback = args.first().cloned().unwrap_or_default();
            match val {
                None | Some(TemplateValue::Null) => Some(TemplateValue::String(fallback)),
                Some(TemplateValue::String(ref s)) if s.is_empty() => {
                    Some(TemplateValue::String(fallback))
                }
                other => other,
            }
        }
        "comma" | "number" => {
            let v = val?;
            if let Some(n) = v.as_f64() {
                Some(TemplateValue::String(format_with_commas(n, None)))
            } else {
                Some(TemplateValue::String(v.to_display_string()))
            }
        }
        "currency" => {
            let v = val?;
            let symbol = args.first().map(String::as_str).unwrap_or("₩");
            if let Some(n) = v.as_f64() {
                let negative = n < 0.0;
                let formatted = format_with_commas(n.abs(), None);
                let out = if negative {
                    format!("-{symbol}{formatted}")
                } else {
                    format!("{symbol}{formatted}")
                };
                Some(TemplateValue::String(out))
            } else {
                Some(TemplateValue::String(format!(
                    "{symbol}{}",
                    v.to_display_string()
                )))
            }
        }
        "fixed" => {
            let v = val?;
            let places = args
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(2)
                .min(12);
            if let Some(n) = v.as_f64() {
                Some(TemplateValue::String(format!("{n:.places$}")))
            } else {
                Some(TemplateValue::String(v.to_display_string()))
            }
        }
        "percent" => {
            let v = val?;
            let places = args
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1)
                .min(8);
            if let Some(n) = v.as_f64() {
                let pct = n * 100.0;
                Some(TemplateValue::String(format!("{pct:.places$}%")))
            } else {
                Some(TemplateValue::String(v.to_display_string()))
            }
        }
        "upper" => {
            let v = val?;
            Some(TemplateValue::String(v.to_display_string().to_uppercase()))
        }
        "lower" => {
            let v = val?;
            Some(TemplateValue::String(v.to_display_string().to_lowercase()))
        }
        "trim" => {
            let v = val?;
            Some(TemplateValue::String(
                v.to_display_string().trim().to_string(),
            ))
        }
        "pad_left" => {
            let v = val?;
            let width = args
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(0);
            let pad_ch = args.get(1).and_then(|s| s.chars().next()).unwrap_or('0');
            let s = v.to_display_string();
            let char_len = s.chars().count();
            if char_len >= width {
                Some(TemplateValue::String(s))
            } else {
                let mut out = String::with_capacity(s.len() + (width - char_len));
                for _ in 0..(width - char_len) {
                    out.push(pad_ch);
                }
                out.push_str(&s);
                Some(TemplateValue::String(out))
            }
        }
        "join" => {
            let v = val?;
            let sep = args.first().map(String::as_str).unwrap_or(", ");
            match v {
                TemplateValue::Array(arr) => {
                    let joined = arr
                        .iter()
                        .map(TemplateValue::to_display_string)
                        .collect::<Vec<_>>()
                        .join(sep);
                    Some(TemplateValue::String(joined))
                }
                other => Some(TemplateValue::String(other.to_display_string())),
            }
        }
        "length" | "len" => {
            let v = val?;
            let len = match v {
                TemplateValue::Array(arr) => arr.len(),
                TemplateValue::Object(map) => map.len(),
                TemplateValue::String(s) => s.chars().count(),
                TemplateValue::Null => 0,
                _ => 1,
            };
            Some(TemplateValue::Number(len as f64))
        }
        "date" => {
            let v = val?;
            let fmt = args.first().map(String::as_str).unwrap_or("%Y-%m-%d");
            let raw = v.to_display_string();
            Some(TemplateValue::String(format_iso_date(&raw, fmt)))
        }
        _ => {
            let suggestions = suggest_template_filter(filter_name);
            let diag = HwpDiagnostic::new(
                DiagnosticCode::UnknownTemplateFilter,
                format!("Unknown template filter `{filter_name}`"),
                format!("알 수 없는 템플릿 필터 `{filter_name}`입니다"),
            )
            .with_span(span)
            .with_suggestions(suggestions);
            diagnostics.push(diag);
            val
        }
    }
}

fn format_plain_number(n: f64) -> String {
    if n.is_nan() || n.is_infinite() {
        return n.to_string();
    }
    if (n - n.round()).abs() < 1e-9 && n.abs() < 1e15 {
        format!("{}", n.round() as i64)
    } else {
        let s = format!("{n:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn format_with_commas(n: f64, fixed_places: Option<usize>) -> String {
    let raw = match fixed_places {
        Some(p) => format!("{n:.p$}"),
        None => format_plain_number(n),
    };
    let (sign, rest) = if let Some(r) = raw.strip_prefix('-') {
        ("-", r)
    } else {
        ("", raw.as_str())
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    let bytes = int_part.as_bytes();
    let mut grouped = String::with_capacity(bytes.len() + bytes.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(b as char);
    }
    match frac_part {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

fn format_iso_date(raw: &str, fmt: &str) -> String {
    // Expects YYYY-MM-DD (optionally followed by T... or space...)
    let date_part = raw.split(['T', ' ']).next().unwrap_or(raw).trim();
    let parts: Vec<&str> = date_part.split('-').collect();
    if parts.len() == 3 {
        let y = parts[0];
        let m = parts[1];
        let d = parts[2];
        fmt.replace("%Y", y).replace("%m", m).replace("%d", d)
    } else {
        raw.to_string()
    }
}

// ===========================================================================
// Template Execution Runner
// ===========================================================================

struct TemplateRunner<'a> {
    opts: &'a TemplateOptions,
    report: TemplateReport,
    replaced_key_set: BTreeSet<String>,
    unresolved_set: BTreeSet<String>,
}

impl<'a> TemplateRunner<'a> {
    /// Processes a list of paragraphs handling block-level `{{#if}}`, `{{#unless}}`,
    /// `{{#each}}`, split-run inline directives, tables, fields, and images.
    fn process_paragraph_list(
        &mut self,
        paragraphs: Vec<Paragraph>,
        scope: &EvalScope<'_>,
        bin_data: &mut Vec<BinDataItem>,
        section_idx: Option<usize>,
        enclosing_cell_box_hu: Option<(i32, i32)>,
    ) -> Vec<Paragraph> {
        let mut out = Vec::with_capacity(paragraphs.len());
        let mut i = 0usize;

        while i < paragraphs.len() {
            if let Some(tag_inner) = standalone_block_tag(&paragraphs[i]) {
                match parse_tag(&tag_inner) {
                    TagKind::IfStart(cond_expr) => {
                        let cond_owned = cond_expr.to_string();
                        if let Some((branches, else_body, end_idx)) =
                            find_matching_if_block(&paragraphs, i, false)
                        {
                            let mut selected: Option<Vec<Paragraph>> = None;
                            if eval_condition(&cond_owned, scope) {
                                selected = Some(branches[0].1.clone());
                            } else {
                                for (branch_cond, branch_body) in branches.iter().skip(1) {
                                    if eval_condition(branch_cond, scope) {
                                        selected = Some(branch_body.clone());
                                        break;
                                    }
                                }
                            }
                            let chosen = selected.unwrap_or(else_body);
                            let rendered = self.process_paragraph_list(
                                chosen,
                                scope,
                                bin_data,
                                section_idx,
                                enclosing_cell_box_hu,
                            );
                            out.extend(rendered);
                            i = end_idx + 1;
                            continue;
                        } else {
                            self.record_unclosed_block("{{#if}}", section_idx, i);
                        }
                    }
                    TagKind::UnlessStart(cond_expr) => {
                        let cond_owned = cond_expr.to_string();
                        if let Some((branches, else_body, end_idx)) =
                            find_matching_if_block(&paragraphs, i, true)
                        {
                            let chosen = if !eval_condition(&cond_owned, scope) {
                                branches[0].1.clone()
                            } else {
                                else_body
                            };
                            let rendered = self.process_paragraph_list(
                                chosen,
                                scope,
                                bin_data,
                                section_idx,
                                enclosing_cell_box_hu,
                            );
                            out.extend(rendered);
                            i = end_idx + 1;
                            continue;
                        } else {
                            self.record_unclosed_block("{{#unless}}", section_idx, i);
                        }
                    }
                    TagKind::EachStart(list_expr) => {
                        let list_path = list_expr.to_string();
                        if let Some((body, else_body, end_idx)) =
                            find_matching_each_block(&paragraphs, i)
                        {
                            match scope.resolve(&list_path) {
                                Some(TemplateValue::Array(items)) if !items.is_empty() => {
                                    let total = items.len();
                                    for (idx, item) in items.into_iter().enumerate() {
                                        let child_scope = scope.push_loop(item, idx, total);
                                        let rendered = self.process_paragraph_list(
                                            body.clone(),
                                            &child_scope,
                                            bin_data,
                                            section_idx,
                                            enclosing_cell_box_hu,
                                        );
                                        out.extend(rendered);
                                        self.report.blocks_repeated += 1;
                                    }
                                }
                                Some(TemplateValue::Array(_)) => {
                                    if !else_body.is_empty() {
                                        let rendered = self.process_paragraph_list(
                                            else_body,
                                            scope,
                                            bin_data,
                                            section_idx,
                                            enclosing_cell_box_hu,
                                        );
                                        out.extend(rendered);
                                    }
                                }
                                _ => {
                                    self.record_missing_var(
                                        &list_path,
                                        scope,
                                        section_idx,
                                        Some(i),
                                        None,
                                    );
                                    if !else_body.is_empty() {
                                        let rendered = self.process_paragraph_list(
                                            else_body,
                                            scope,
                                            bin_data,
                                            section_idx,
                                            enclosing_cell_box_hu,
                                        );
                                        out.extend(rendered);
                                    }
                                }
                            }
                            i = end_idx + 1;
                            continue;
                        } else {
                            self.record_unclosed_block("{{#each}}", section_idx, i);
                        }
                    }
                    _ => {}
                }
            }

            let mut p = paragraphs[i].clone();
            self.process_paragraph(
                &mut p,
                scope,
                bin_data,
                section_idx,
                Some(i),
                enclosing_cell_box_hu,
            );
            out.push(p);
            i += 1;
        }

        out
    }

    fn process_paragraph(
        &mut self,
        p: &mut Paragraph,
        scope: &EvalScope<'_>,
        bin_data: &mut Vec<BinDataItem>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
        enclosing_cell_box_hu: Option<(i32, i32)>,
    ) {
        let old_runs = std::mem::take(&mut p.runs);
        let mut new_runs: Vec<Run> = Vec::with_capacity(old_runs.len());

        let mut seg_start = 0usize;
        while seg_start < old_runs.len() {
            if old_runs[seg_start].control.is_some() {
                let mut ctrl_run = old_runs[seg_start].clone();
                // Process any text attached alongside a control (rare, defensive)
                if !ctrl_run.text.is_empty() && ctrl_run.text.contains("{{") {
                    let styled = self.render_stitched_text(
                        &[Run::text(ctrl_run.char_shape_id, ctrl_run.text.clone())],
                        scope,
                        bin_data,
                        section_idx,
                        para_idx,
                        enclosing_cell_box_hu,
                    );
                    ctrl_run.text = styled
                        .into_iter()
                        .filter(|r| r.control.is_none())
                        .map(|r| r.text)
                        .collect();
                }

                if let Some(ctrl) = &mut ctrl_run.control {
                    match ctrl {
                        InlineControl::Table(tbl) => {
                            self.process_table(tbl, scope, bin_data, section_idx, para_idx);
                        }
                        InlineControl::Field(f) => {
                            if self.opts.bind_click_here_fields
                                && matches!(f.kind, FieldKind::ClickHere)
                                && !f.name.is_empty()
                                && let Some(val) = scope.resolve(&f.name)
                            {
                                f.text = val.to_display_string();
                                self.report.fields_bound += 1;
                                self.replaced_key_set.insert(f.name.clone());
                            } else if f.text.contains("{{") {
                                let rendered =
                                    self.render_plain_string(&f.text, scope, section_idx, para_idx);
                                f.text = rendered;
                            }
                        }
                        InlineControl::Picture(pic) => {
                            let slot_key =
                                extract_image_slot_from_alt(&pic.alt_text).or_else(|| {
                                    let alt = pic.alt_text.trim();
                                    if !alt.is_empty()
                                        && matches!(
                                            scope.resolve(alt),
                                            Some(TemplateValue::Image { .. })
                                        )
                                    {
                                        Some(alt.to_string())
                                    } else {
                                        None
                                    }
                                });
                            if let Some(slot) = slot_key {
                                let box_w = pic.width.raw().max(HwpUnit::from_mm(5.0).raw());
                                let box_h = pic.height.raw().max(HwpUnit::from_mm(5.0).raw());
                                if let Some(new_pic) = self.build_bound_picture(
                                    &slot,
                                    None,
                                    None,
                                    None,
                                    Some((box_w, box_h)),
                                    scope,
                                    bin_data,
                                    section_idx,
                                    para_idx,
                                ) {
                                    pic.bin_item_id = new_pic.bin_item_id;
                                    pic.width = new_pic.width;
                                    pic.height = new_pic.height;
                                    pic.alt_text = slot;
                                }
                            }
                        }
                        InlineControl::TextBox(tb) => {
                            let ps = std::mem::take(&mut tb.paragraphs);
                            tb.paragraphs =
                                self.process_paragraph_list(ps, scope, bin_data, section_idx, None);
                        }
                        InlineControl::Shape(sh) => {
                            let ps = std::mem::take(&mut sh.paragraphs);
                            sh.paragraphs =
                                self.process_paragraph_list(ps, scope, bin_data, section_idx, None);
                        }
                        InlineControl::Footnote(fn_obj) => {
                            let ps = std::mem::take(&mut fn_obj.paragraphs);
                            fn_obj.paragraphs =
                                self.process_paragraph_list(ps, scope, bin_data, section_idx, None);
                        }
                        _ => {}
                    }
                }

                new_runs.push(ctrl_run);
                seg_start += 1;
                continue;
            }

            // Collect maximal contiguous slice of text-only runs for Split-Run Stitching!
            let mut seg_end = seg_start + 1;
            while seg_end < old_runs.len() && old_runs[seg_end].control.is_none() {
                seg_end += 1;
            }

            let segment = &old_runs[seg_start..seg_end];
            let has_braces = segment.iter().any(|r| r.text.contains('{'));
            if has_braces {
                let stitched = self.render_stitched_text(
                    segment,
                    scope,
                    bin_data,
                    section_idx,
                    para_idx,
                    enclosing_cell_box_hu,
                );
                new_runs.extend(stitched);
            } else {
                new_runs.extend_from_slice(segment);
            }
            seg_start = seg_end;
        }

        p.runs = new_runs;
    }

    /// Stitches consecutive text runs into a unified character/byte stream with per-byte
    /// `char_shape_id` origins, evaluates inline `{{#if}}`/`{{#unless}}`/`{{#each}}`,
    /// `{{image:slot}}`, and `{{expr | filter}}`, and rebuilds runs preserving the
    /// starting run's `char_shape_id` for every replaced placeholder!
    fn render_stitched_text(
        &mut self,
        segment: &[Run],
        scope: &EvalScope<'_>,
        bin_data: &mut Vec<BinDataItem>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
        enclosing_cell_box_hu: Option<(i32, i32)>,
    ) -> Vec<Run> {
        let mut full_text = String::new();
        let mut byte_cs: Vec<u16> = Vec::new();
        for run in segment {
            full_text.push_str(&run.text);
            byte_cs.resize(full_text.len(), run.char_shape_id);
        }

        if !full_text.contains("{{") {
            return segment.to_vec();
        }

        let mut emitted: Vec<Run> = Vec::new();
        self.eval_inline_slice(
            &full_text,
            &byte_cs,
            scope,
            bin_data,
            section_idx,
            para_idx,
            enclosing_cell_box_hu,
            &mut emitted,
        );
        coalesce_adjacent_text_runs(emitted)
    }

    #[allow(clippy::too_many_arguments)]
    fn eval_inline_slice(
        &mut self,
        text: &str,
        byte_cs: &[u16],
        scope: &EvalScope<'_>,
        bin_data: &mut Vec<BinDataItem>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
        enclosing_cell_box_hu: Option<(i32, i32)>,
        out: &mut Vec<Run>,
    ) {
        let tokens = scan_tokens(text);
        if tokens.is_empty() {
            push_styled_literal(text, byte_cs, 0, text.len(), out);
            return;
        }

        let mut cursor = 0usize;
        let mut t_idx = 0usize;

        while t_idx < tokens.len() {
            let tok = tokens[t_idx];
            if tok.start > cursor {
                push_styled_literal(text, byte_cs, cursor, tok.start, out);
            }
            let tok_cs = byte_cs.get(tok.start).copied().unwrap_or(0);

            match parse_tag(tok.inner) {
                TagKind::IfStart(cond) => {
                    if let Some((branches, else_range, close_t_idx)) =
                        find_inline_if_branches(&tokens, t_idx, false)
                    {
                        let mut chosen: Option<(usize, usize)> = None;
                        if eval_condition(cond, scope) {
                            chosen = Some(branches[0].1);
                        } else {
                            for (bc, br) in branches.iter().skip(1) {
                                if eval_condition(bc, scope) {
                                    chosen = Some(*br);
                                    break;
                                }
                            }
                        }
                        if let Some((bs, be)) = chosen.or(else_range) {
                            self.eval_inline_slice(
                                &text[bs..be],
                                &byte_cs[bs..be],
                                scope,
                                bin_data,
                                section_idx,
                                para_idx,
                                enclosing_cell_box_hu,
                                out,
                            );
                        }
                        cursor = tokens[close_t_idx].end;
                        t_idx = close_t_idx + 1;
                        continue;
                    } else {
                        self.record_unclosed_block("{{#if}}", section_idx, para_idx.unwrap_or(0));
                        push_styled_literal(text, byte_cs, tok.start, tok.end, out);
                    }
                }
                TagKind::UnlessStart(cond) => {
                    if let Some((branches, else_range, close_t_idx)) =
                        find_inline_if_branches(&tokens, t_idx, true)
                    {
                        let chosen = if !eval_condition(cond, scope) {
                            Some(branches[0].1)
                        } else {
                            else_range
                        };
                        if let Some((bs, be)) = chosen {
                            self.eval_inline_slice(
                                &text[bs..be],
                                &byte_cs[bs..be],
                                scope,
                                bin_data,
                                section_idx,
                                para_idx,
                                enclosing_cell_box_hu,
                                out,
                            );
                        }
                        cursor = tokens[close_t_idx].end;
                        t_idx = close_t_idx + 1;
                        continue;
                    } else {
                        self.record_unclosed_block(
                            "{{#unless}}",
                            section_idx,
                            para_idx.unwrap_or(0),
                        );
                        push_styled_literal(text, byte_cs, tok.start, tok.end, out);
                    }
                }
                TagKind::EachStart(list_expr) => {
                    if let Some((body_range, else_range, close_t_idx)) =
                        find_inline_each_range(&tokens, t_idx)
                    {
                        match scope.resolve(list_expr) {
                            Some(TemplateValue::Array(items)) if !items.is_empty() => {
                                let total = items.len();
                                let (bs, be) = body_range;
                                for (idx, item) in items.into_iter().enumerate() {
                                    let child_scope = scope.push_loop(item, idx, total);
                                    self.eval_inline_slice(
                                        &text[bs..be],
                                        &byte_cs[bs..be],
                                        &child_scope,
                                        bin_data,
                                        section_idx,
                                        para_idx,
                                        enclosing_cell_box_hu,
                                        out,
                                    );
                                    self.report.blocks_repeated += 1;
                                }
                            }
                            Some(TemplateValue::Array(_)) => {
                                if let Some((es, ee)) = else_range {
                                    self.eval_inline_slice(
                                        &text[es..ee],
                                        &byte_cs[es..ee],
                                        scope,
                                        bin_data,
                                        section_idx,
                                        para_idx,
                                        enclosing_cell_box_hu,
                                        out,
                                    );
                                }
                            }
                            _ => {
                                self.record_missing_var(
                                    list_expr,
                                    scope,
                                    section_idx,
                                    para_idx,
                                    None,
                                );
                                if let Some((es, ee)) = else_range {
                                    self.eval_inline_slice(
                                        &text[es..ee],
                                        &byte_cs[es..ee],
                                        scope,
                                        bin_data,
                                        section_idx,
                                        para_idx,
                                        enclosing_cell_box_hu,
                                        out,
                                    );
                                }
                            }
                        }
                        cursor = tokens[close_t_idx].end;
                        t_idx = close_t_idx + 1;
                        continue;
                    } else {
                        self.record_unclosed_block("{{#each}}", section_idx, para_idx.unwrap_or(0));
                        push_styled_literal(text, byte_cs, tok.start, tok.end, out);
                    }
                }
                TagKind::Image(spec) => {
                    if let Some(pic) = self.build_bound_picture(
                        &spec.slot,
                        spec.width_mm,
                        spec.height_mm,
                        spec.fit,
                        enclosing_cell_box_hu,
                        scope,
                        bin_data,
                        section_idx,
                        para_idx,
                    ) {
                        out.push(Run::control(tok_cs, InlineControl::Picture(pic)));
                    } else if self.opts.effective_missing_policy() == MissingVarPolicy::KeepLiteral
                    {
                        out.push(Run::text(tok_cs, &text[tok.start..tok.end]));
                    }
                }
                TagKind::Expr(expr) => {
                    let rendered = self.eval_interpolation(
                        expr,
                        &text[tok.start..tok.end],
                        scope,
                        section_idx,
                        para_idx,
                    );
                    if !rendered.is_empty() {
                        out.push(Run::text(tok_cs, rendered));
                    }
                }
                TagKind::Else
                | TagKind::ElseIf(_)
                | TagKind::IfEnd
                | TagKind::UnlessEnd
                | TagKind::EachEnd => {
                    // Stray closing/else tag — keep literal to avoid silent data loss
                    push_styled_literal(text, byte_cs, tok.start, tok.end, out);
                }
            }

            cursor = tok.end;
            t_idx += 1;
        }

        if cursor < text.len() {
            push_styled_literal(text, byte_cs, cursor, text.len(), out);
        }
    }

    fn render_plain_string(
        &mut self,
        input: &str,
        scope: &EvalScope<'_>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
    ) -> String {
        let mut dummy_bin = Vec::new();
        let runs = self.render_stitched_text(
            &[Run::text(0, input)],
            scope,
            &mut dummy_bin,
            section_idx,
            para_idx,
            None,
        );
        runs.into_iter().map(|r| r.text).collect()
    }

    fn eval_interpolation(
        &mut self,
        expr: &str,
        raw_token: &str,
        scope: &EvalScope<'_>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
    ) -> String {
        let pipeline = split_pipeline(expr);
        let base_expr = pipeline.first().copied().unwrap_or("").trim();
        let filters = &pipeline[1..];

        let mut val = if (base_expr.starts_with('"')
            && base_expr.ends_with('"')
            && base_expr.len() >= 2)
            || (base_expr.starts_with('\'') && base_expr.ends_with('\'') && base_expr.len() >= 2)
        {
            Some(TemplateValue::String(
                base_expr[1..base_expr.len() - 1].to_string(),
            ))
        } else if let Ok(n) = base_expr.parse::<f64>() {
            Some(TemplateValue::Number(n))
        } else {
            scope.resolve(base_expr)
        };

        let mut span = DiagnosticSpan::new();
        if let Some(s) = section_idx {
            span = span.with_section(s);
        }
        if let Some(p) = para_idx {
            span = span.with_paragraph(p);
        }
        span = span.with_snippet(raw_token.to_string(), 0, raw_token.chars().count());

        let has_default_filter = filters
            .iter()
            .any(|f| parse_filter_call(f).0.eq_ignore_ascii_case("default"));

        for f_raw in filters {
            let (fname, fargs) = parse_filter_call(f_raw);
            val = apply_filter(
                val,
                fname,
                &fargs,
                span.clone(),
                &mut self.report.diagnostics,
            );
        }

        match val {
            Some(v) => {
                self.report.variables_bound += 1;
                if !base_expr.is_empty()
                    && !base_expr.starts_with('"')
                    && !base_expr.starts_with('\'')
                {
                    self.replaced_key_set.insert(base_expr.to_string());
                }
                v.to_display_string()
            }
            None => {
                if has_default_filter {
                    String::new()
                } else {
                    self.record_missing_var(
                        base_expr,
                        scope,
                        section_idx,
                        para_idx,
                        Some(raw_token),
                    );
                    match self.opts.effective_missing_policy() {
                        MissingVarPolicy::KeepLiteral => raw_token.to_string(),
                        MissingVarPolicy::EmptyString | MissingVarPolicy::Error => String::new(),
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_bound_picture(
        &mut self,
        slot: &str,
        explicit_w_mm: Option<f64>,
        explicit_h_mm: Option<f64>,
        explicit_fit: Option<ImageSlotFit>,
        enclosing_box_hu: Option<(i32, i32)>,
        scope: &EvalScope<'_>,
        bin_data: &mut Vec<BinDataItem>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
    ) -> Option<PictureObject> {
        let Some(val) = scope.resolve(slot) else {
            self.record_missing_var(slot, scope, section_idx, para_idx, None);
            return None;
        };

        let (bytes, ext, val_fit) = match val {
            TemplateValue::Image { bytes, ext, fit } => (bytes, ext, fit),
            _ => {
                let mut span = DiagnosticSpan::new();
                if let Some(s) = section_idx {
                    span = span.with_section(s);
                }
                if let Some(p) = para_idx {
                    span = span.with_paragraph(p);
                }
                self.report.diagnostics.push(
                    HwpDiagnostic::new(
                        DiagnosticCode::TemplateImageError,
                        format!("Template key `{slot}` is not a TemplateValue::Image"),
                        format!(
                            "템플릿 키 `{slot}`의 값이 이미지(TemplateValue::Image)가 아닙니다"
                        ),
                    )
                    .with_span(span),
                );
                return None;
            }
        };

        if bytes.is_empty() {
            let mut span = DiagnosticSpan::new();
            if let Some(s) = section_idx {
                span = span.with_section(s);
            }
            if let Some(p) = para_idx {
                span = span.with_paragraph(p);
            }
            self.report.diagnostics.push(
                HwpDiagnostic::new(
                    DiagnosticCode::TemplateImageError,
                    format!("Image slot `{slot}` received empty bytes"),
                    format!("이미지 슬롯 `{slot}`에 빈 바이트가 전달되었습니다"),
                )
                .with_span(span),
            );
            return None;
        }

        let clean_ext = ext.trim_start_matches('.').to_ascii_lowercase();
        let clean_ext = if clean_ext.is_empty() {
            detect_image_ext(&bytes).unwrap_or("png").to_string()
        } else {
            clean_ext
        };

        let bin_item_id = register_bin_data_dedup(bin_data, &bytes, &clean_ext);
        let fit = explicit_fit.unwrap_or(val_fit);

        let default_w_hu = HwpUnit::from_mm(self.opts.default_image_width_mm).raw();
        let default_h_hu = HwpUnit::from_mm(self.opts.default_image_height_mm).raw();
        let (box_w_hu, box_h_hu) = match (explicit_w_mm, explicit_h_mm, enclosing_box_hu) {
            (Some(w), Some(h), _) => (HwpUnit::from_mm(w).raw(), HwpUnit::from_mm(h).raw()),
            (Some(w), None, Some((_, bh))) => (HwpUnit::from_mm(w).raw(), bh),
            (None, Some(h), Some((bw, _))) => (bw, HwpUnit::from_mm(h).raw()),
            (Some(w), None, None) => (HwpUnit::from_mm(w).raw(), default_h_hu),
            (None, Some(h), None) => (default_w_hu, HwpUnit::from_mm(h).raw()),
            (None, None, Some((bw, bh))) => (bw, bh),
            (None, None, None) => (default_w_hu, default_h_hu),
        };

        let (final_w_hu, final_h_hu) =
            compute_fitted_image_dimensions(&bytes, box_w_hu, box_h_hu, fit);

        self.report.replaced_images += 1;
        self.replaced_key_set.insert(slot.to_string());

        Some(PictureObject {
            bin_item_id,
            width: HwpUnit::new(final_w_hu.max(100)),
            height: HwpUnit::new(final_h_hu.max(100)),
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            alt_text: slot.to_string(),
        })
    }

    /// Processes a [`Table`] including Dynamic Table Row Cloning (`{{#each}}` ... `{{/each}}`),
    /// conditional table rows (`{{#if}}` ... `{{/if}}`), formula row shifting, cell template binding,
    /// and nested tables.
    fn process_table(
        &mut self,
        tbl: &mut Table,
        scope: &EvalScope<'_>,
        bin_data: &mut Vec<BinDataItem>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
    ) {
        // Phase 1: Expand table-row-level `{{#each ...}}` and `{{#if ...}}` directives.
        let mut r = 0usize;
        while r < tbl.rows.len() {
            if let Some(directive) = detect_row_start_directive(&tbl.rows[r]) {
                match directive {
                    RowDirective::Each(list_path) => {
                        if let Some((end_r, else_r)) = find_matching_table_each_row(&tbl.rows, r) {
                            let band_len = match else_r {
                                Some(er) => er - r,
                                None => end_r - r + 1,
                            };
                            let total_template_rows = end_r - r + 1;

                            // Extract prototype rows and strip `{{#each}}` / `{{/each}}` markers
                            let mut proto_rows: Vec<TableRow> = tbl.rows[r..r + band_len].to_vec();
                            strip_row_directive_tokens(&mut proto_rows[0], true, false);
                            if else_r.is_none() {
                                let last_idx = proto_rows.len() - 1;
                                strip_row_directive_tokens(&mut proto_rows[last_idx], false, true);
                            }

                            let else_rows: Vec<TableRow> = if let Some(er) = else_r {
                                let mut erows = tbl.rows[er..=end_r].to_vec();
                                strip_row_else_token(&mut erows[0]);
                                let last_idx = erows.len() - 1;
                                strip_row_directive_tokens(&mut erows[last_idx], false, true);
                                erows
                            } else {
                                Vec::new()
                            };

                            let items_opt = match scope.resolve(&list_path) {
                                Some(TemplateValue::Array(arr)) => Some(arr),
                                _ => {
                                    self.record_missing_var(
                                        &list_path,
                                        scope,
                                        section_idx,
                                        para_idx,
                                        None,
                                    );
                                    None
                                }
                            };

                            let mut expanded_rows: Vec<TableRow> = Vec::new();
                            let effective_items = items_opt.unwrap_or_default();
                            let item_count = effective_items.len();

                            if item_count > 0 {
                                for (idx, item) in effective_items.into_iter().enumerate() {
                                    let child_scope = scope.push_loop(item, idx, item_count);
                                    let mut cloned = proto_rows.clone();
                                    let row_shift = (idx * band_len) as isize;
                                    if row_shift != 0 {
                                        for crow in &mut cloned {
                                            shift_row_formulas(
                                                crow,
                                                r,
                                                r + band_len - 1,
                                                row_shift,
                                                None,
                                            );
                                        }
                                    }
                                    for crow in &mut cloned {
                                        self.bind_table_row(
                                            crow,
                                            &child_scope,
                                            bin_data,
                                            section_idx,
                                            para_idx,
                                        );
                                    }
                                    self.report.cloned_rows += cloned.len();
                                    expanded_rows.extend(cloned);
                                }
                            } else if !else_rows.is_empty() {
                                let mut bound_else = else_rows;
                                for erow in &mut bound_else {
                                    self.bind_table_row(
                                        erow,
                                        scope,
                                        bin_data,
                                        section_idx,
                                        para_idx,
                                    );
                                }
                                expanded_rows.extend(bound_else);
                            }

                            let new_band_rows = expanded_rows.len();
                            let delta = new_band_rows as isize - total_template_rows as isize;

                            // Adjust any straddling `row_span` from rows above `r`.
                            if delta != 0 {
                                for (above_r, row) in tbl.rows.iter_mut().enumerate().take(r) {
                                    for cell in &mut row.cells {
                                        let span_end = above_r + usize::from(cell.row_span.max(1));
                                        if span_end > r {
                                            let adjusted =
                                                (cell.row_span as isize + delta).max(1) as u16;
                                            cell.row_span = adjusted;
                                        }
                                    }
                                }
                            }

                            // Shift formulas in rows strictly below `end_r` (and expand ranges ending at `end_r`)
                            let expanded_last_row = if new_band_rows > 0 {
                                Some(r + new_band_rows - 1)
                            } else {
                                None
                            };
                            for below_row in tbl.rows.iter_mut().skip(end_r + 1) {
                                shift_row_formulas(
                                    below_row,
                                    end_r + 1,
                                    usize::MAX,
                                    delta,
                                    expanded_last_row.map(|new_end| (r, r + band_len - 1, new_end)),
                                );
                            }

                            // Splice expanded rows in place of `r..=end_r`
                            tbl.rows.splice(r..=end_r, expanded_rows);
                            r += new_band_rows;
                            continue;
                        } else {
                            self.record_unclosed_block(
                                "{{#each}} (table row)",
                                section_idx,
                                para_idx.unwrap_or(0),
                            );
                        }
                    }
                    RowDirective::If { cond, inverted } => {
                        if let Some(end_r) = find_matching_table_if_row(&tbl.rows, r, inverted) {
                            let cond_val = eval_condition(&cond, scope);
                            let keep = if inverted { !cond_val } else { cond_val };
                            if keep {
                                strip_row_directive_tokens(&mut tbl.rows[r], true, false);
                                strip_row_directive_tokens(&mut tbl.rows[end_r], false, true);
                                // Fall through to bind rows in place
                            } else {
                                let removed = end_r - r + 1;
                                // Adjust straddling row_spans above
                                for (above_r, row) in tbl.rows.iter_mut().enumerate().take(r) {
                                    for cell in &mut row.cells {
                                        let span_end = above_r + usize::from(cell.row_span.max(1));
                                        if span_end > r {
                                            cell.row_span =
                                                cell.row_span.saturating_sub(removed as u16).max(1);
                                        }
                                    }
                                }
                                for below_row in tbl.rows.iter_mut().skip(end_r + 1) {
                                    shift_row_formulas(
                                        below_row,
                                        end_r + 1,
                                        usize::MAX,
                                        -(removed as isize),
                                        None,
                                    );
                                }
                                tbl.rows.drain(r..=end_r);
                                continue;
                            }
                        } else {
                            self.record_unclosed_block(
                                if inverted { "{{#unless}}" } else { "{{#if}}" },
                                section_idx,
                                para_idx.unwrap_or(0),
                            );
                        }
                    }
                }
            }

            // Regular row: bind all cells
            let mut row = tbl.rows[r].clone();
            self.bind_table_row(&mut row, scope, bin_data, section_idx, para_idx);
            tbl.rows[r] = row;
            r += 1;
        }

        tbl.row_count = tbl.rows.len() as u16;
        reindex_table_cells(tbl);
    }

    fn bind_table_row(
        &mut self,
        row: &mut TableRow,
        scope: &EvalScope<'_>,
        bin_data: &mut Vec<BinDataItem>,
        section_idx: Option<usize>,
        _para_idx: Option<usize>,
    ) {
        for cell in &mut row.cells {
            let inner_w = (cell.width.raw() - cell.margin.left.raw() - cell.margin.right.raw())
                .max(HwpUnit::from_mm(8.0).raw());
            let inner_h = if cell.height.raw() > 0 {
                (cell.height.raw() - cell.margin.top.raw() - cell.margin.bottom.raw())
                    .max(HwpUnit::from_mm(8.0).raw())
            } else {
                HwpUnit::from_mm(self.opts.default_image_height_mm).raw()
            };

            let ps = std::mem::take(&mut cell.paragraphs);
            cell.paragraphs = self.process_paragraph_list(
                ps,
                scope,
                bin_data,
                section_idx,
                Some((inner_w, inner_h)),
            );

            // If cell text evaluated into a formula starting with `=` and cell.formula is None, wire it.
            if cell.formula.is_none() {
                let txt = cell.plain_text();
                let trimmed = txt.trim();
                if trimmed.starts_with('=') && trimmed.len() > 1 {
                    cell.formula = Some(trimmed.to_string());
                }
            }
        }
    }

    fn record_missing_var(
        &mut self,
        var_name: &str,
        scope: &EvalScope<'_>,
        section_idx: Option<usize>,
        para_idx: Option<usize>,
        snippet: Option<&str>,
    ) {
        if var_name.is_empty() {
            return;
        }
        self.unresolved_set.insert(var_name.to_string());
        let candidates = scope.all_candidate_keys();
        let suggestions = did_you_mean(var_name, candidates.iter().map(String::as_str));

        let mut span = DiagnosticSpan::new();
        if let Some(s) = section_idx {
            span = span.with_section(s);
        }
        if let Some(p) = para_idx {
            span = span.with_paragraph(p);
        }
        if let Some(snip) = snippet {
            span = span.with_snippet(snip.to_string(), 0, snip.chars().count());
        }

        let code = match self.opts.effective_missing_policy() {
            MissingVarPolicy::Error => DiagnosticCode::MissingTemplateVar,
            MissingVarPolicy::KeepLiteral | MissingVarPolicy::EmptyString => {
                DiagnosticCode::UnresolvedTemplateVar
            }
        };

        let diag = HwpDiagnostic::new(
            code,
            format!("Unresolved template placeholder `{var_name}`"),
            format!("템플릿 변수 `{var_name}`을(를) 컨텍스트에서 찾을 수 없습니다"),
        )
        .with_span(span)
        .with_suggestions(suggestions);
        self.report.diagnostics.push(diag);
    }

    fn record_unclosed_block(&mut self, tag: &str, section_idx: Option<usize>, para_idx: usize) {
        let mut span = DiagnosticSpan::new().with_paragraph(para_idx);
        if let Some(s) = section_idx {
            span = span.with_section(s);
        }
        let diag = HwpDiagnostic::new(
            DiagnosticCode::UnclosedTemplateBlock,
            format!("Unclosed template directive {tag}"),
            format!("닫히지 않은 템플릿 지시문 {tag}입니다"),
        )
        .with_span(span.clone())
        .with_related(RelatedSpan::new(
            format!("opening directive {tag} starts here"),
            format!("여는 지시문 {tag}이(가) 여기에서 시작되었습니다"),
            span,
        ));
        self.report.diagnostics.push(diag);
    }
}

// ===========================================================================
// Styled Run Helpers & Block Matching Helpers
// ===========================================================================

fn push_styled_literal(text: &str, byte_cs: &[u16], start: usize, end: usize, out: &mut Vec<Run>) {
    if start >= end {
        return;
    }
    let slice = &text[start..end];
    let mut run_start = 0usize;
    let mut current_cs = byte_cs.get(start).copied().unwrap_or(0);

    for (rel_idx, _) in slice.char_indices() {
        let cs = byte_cs.get(start + rel_idx).copied().unwrap_or(current_cs);
        if cs != current_cs {
            if rel_idx > run_start {
                out.push(Run::text(current_cs, &slice[run_start..rel_idx]));
            }
            run_start = rel_idx;
            current_cs = cs;
        }
    }
    if run_start < slice.len() {
        out.push(Run::text(current_cs, &slice[run_start..]));
    }
}

fn coalesce_adjacent_text_runs(runs: Vec<Run>) -> Vec<Run> {
    let mut merged: Vec<Run> = Vec::with_capacity(runs.len());
    for run in runs {
        if run.control.is_none()
            && let Some(last) = merged.last_mut()
            && last.control.is_none()
            && last.char_shape_id == run.char_shape_id
        {
            last.text.push_str(&run.text);
            continue;
        }
        merged.push(run);
    }
    merged
}

type IfBranches = Vec<(String, Vec<Paragraph>)>;

fn find_matching_if_block(
    paragraphs: &[Paragraph],
    start: usize,
    is_unless: bool,
) -> Option<(IfBranches, Vec<Paragraph>, usize)> {
    let mut depth = 0usize;
    let mut branches: IfBranches = Vec::new();
    let mut current_cond = String::new();
    let mut current_body: Vec<Paragraph> = Vec::new();
    let mut in_else = false;

    for (idx, p) in paragraphs.iter().enumerate().skip(start + 1) {
        if let Some(tag) = standalone_block_tag(p) {
            match parse_tag(&tag) {
                TagKind::IfStart(_) | TagKind::UnlessStart(_) => {
                    depth += 1;
                    current_body.push(p.clone());
                }
                TagKind::IfEnd if !is_unless && depth == 0 => {
                    if in_else {
                        return Some((branches, current_body, idx));
                    } else {
                        branches.push((current_cond, current_body));
                        return Some((branches, Vec::new(), idx));
                    }
                }
                TagKind::UnlessEnd if is_unless && depth == 0 => {
                    if in_else {
                        return Some((branches, current_body, idx));
                    } else {
                        branches.push((current_cond, current_body));
                        return Some((branches, Vec::new(), idx));
                    }
                }
                TagKind::IfEnd | TagKind::UnlessEnd => {
                    depth = depth.saturating_sub(1);
                    current_body.push(p.clone());
                }
                TagKind::ElseIf(next_cond) if !is_unless && depth == 0 && !in_else => {
                    branches.push((current_cond, std::mem::take(&mut current_body)));
                    current_cond = next_cond.to_string();
                }
                TagKind::Else if depth == 0 && !in_else => {
                    branches.push((current_cond, std::mem::take(&mut current_body)));
                    current_cond = String::new();
                    in_else = true;
                }
                _ => current_body.push(p.clone()),
            }
        } else {
            current_body.push(p.clone());
        }
    }
    None
}

fn find_matching_each_block(
    paragraphs: &[Paragraph],
    start: usize,
) -> Option<(Vec<Paragraph>, Vec<Paragraph>, usize)> {
    let mut depth = 0usize;
    let mut body = Vec::new();
    let mut else_body = Vec::new();
    let mut in_else = false;

    for (idx, p) in paragraphs.iter().enumerate().skip(start + 1) {
        if let Some(tag) = standalone_block_tag(p) {
            match parse_tag(&tag) {
                TagKind::EachStart(_) => {
                    depth += 1;
                    if in_else {
                        else_body.push(p.clone());
                    } else {
                        body.push(p.clone());
                    }
                }
                TagKind::EachEnd if depth == 0 => {
                    return Some((body, else_body, idx));
                }
                TagKind::EachEnd => {
                    depth = depth.saturating_sub(1);
                    if in_else {
                        else_body.push(p.clone());
                    } else {
                        body.push(p.clone());
                    }
                }
                TagKind::Else if depth == 0 && !in_else => {
                    in_else = true;
                }
                _ => {
                    if in_else {
                        else_body.push(p.clone());
                    } else {
                        body.push(p.clone());
                    }
                }
            }
        } else if in_else {
            else_body.push(p.clone());
        } else {
            body.push(p.clone());
        }
    }
    None
}

type ByteSpan = (usize, usize);
type InlineIfBranches<'a> = Vec<(&'a str, ByteSpan)>;
type InlineIfMatch<'a> = (InlineIfBranches<'a>, Option<ByteSpan>, usize);
type InlineEachMatch = (ByteSpan, Option<ByteSpan>, usize);

fn find_inline_if_branches<'a>(
    tokens: &[RawToken<'a>],
    start_idx: usize,
    is_unless: bool,
) -> Option<InlineIfMatch<'a>> {
    let mut depth = 0usize;
    let mut branches: InlineIfBranches<'a> = Vec::new();
    let mut seg_start = tokens[start_idx].end;
    let mut seg_cond = "";
    let mut in_else = false;

    for (idx, tok) in tokens.iter().enumerate().skip(start_idx + 1) {
        match parse_tag(tok.inner) {
            TagKind::IfStart(_) | TagKind::UnlessStart(_) => depth += 1,
            TagKind::IfEnd if !is_unless && depth == 0 => {
                if in_else {
                    return Some((branches, Some((seg_start, tok.start)), idx));
                } else {
                    branches.push((seg_cond, (seg_start, tok.start)));
                    return Some((branches, None, idx));
                }
            }
            TagKind::UnlessEnd if is_unless && depth == 0 => {
                if in_else {
                    return Some((branches, Some((seg_start, tok.start)), idx));
                } else {
                    branches.push((seg_cond, (seg_start, tok.start)));
                    return Some((branches, None, idx));
                }
            }
            TagKind::IfEnd | TagKind::UnlessEnd => depth = depth.saturating_sub(1),
            TagKind::ElseIf(next_cond) if !is_unless && depth == 0 && !in_else => {
                branches.push((seg_cond, (seg_start, tok.start)));
                seg_cond = next_cond;
                seg_start = tok.end;
            }
            TagKind::Else if depth == 0 && !in_else => {
                branches.push((seg_cond, (seg_start, tok.start)));
                in_else = true;
                seg_start = tok.end;
            }
            _ => {}
        }
    }
    None
}

fn find_inline_each_range(tokens: &[RawToken<'_>], start_idx: usize) -> Option<InlineEachMatch> {
    let mut depth = 0usize;
    let body_start = tokens[start_idx].end;
    let mut body_range: Option<ByteSpan> = None;
    let mut else_start: Option<usize> = None;

    for (idx, tok) in tokens.iter().enumerate().skip(start_idx + 1) {
        match parse_tag(tok.inner) {
            TagKind::EachStart(_) => depth += 1,
            TagKind::EachEnd if depth == 0 => {
                return if let Some(es) = else_start {
                    Some((
                        body_range.unwrap_or((body_start, body_start)),
                        Some((es, tok.start)),
                        idx,
                    ))
                } else {
                    Some(((body_start, tok.start), None, idx))
                };
            }
            TagKind::EachEnd => depth = depth.saturating_sub(1),
            TagKind::Else if depth == 0 && else_start.is_none() => {
                body_range = Some((body_start, tok.start));
                else_start = Some(tok.end);
            }
            _ => {}
        }
    }
    None
}

// ===========================================================================
// Table-Row Directive Detection, Token Stripping & Formula Shifting
// ===========================================================================

enum RowDirective {
    Each(String),
    If { cond: String, inverted: bool },
}

fn row_concat_text(row: &TableRow) -> String {
    let mut out = String::new();
    for cell in &row.cells {
        for p in &cell.paragraphs {
            out.push_str(&concat_text_runs(p));
        }
        out.push(' ');
    }
    out
}

/// Detects whether a table row begins a row-level `{{#each ...}}` or `{{#if ...}}` directive.
/// A directive inside a single cell that ALSO closes inside the same cell is treated as inline,
/// NOT row-level! A directive that opens in one cell and closes in a different cell (or a later row)
/// is treated as row-level.
fn detect_row_start_directive(row: &TableRow) -> Option<RowDirective> {
    let first_cell = row.cells.first()?;
    let mut first_cell_text = String::new();
    for p in &first_cell.paragraphs {
        first_cell_text.push_str(&concat_text_runs(p));
    }
    let tokens = scan_tokens(&first_cell_text);
    for (idx, tok) in tokens.iter().enumerate() {
        match parse_tag(tok.inner) {
            TagKind::EachStart(expr) if find_inline_each_range(&tokens, idx).is_none() => {
                return Some(RowDirective::Each(expr.to_string()));
            }
            TagKind::IfStart(cond) if find_inline_if_branches(&tokens, idx, false).is_none() => {
                return Some(RowDirective::If {
                    cond: cond.to_string(),
                    inverted: false,
                });
            }
            TagKind::UnlessStart(cond) if find_inline_if_branches(&tokens, idx, true).is_none() => {
                return Some(RowDirective::If {
                    cond: cond.to_string(),
                    inverted: true,
                });
            }
            _ => {}
        }
    }
    None
}

fn find_matching_table_each_row(
    rows: &[TableRow],
    start_r: usize,
) -> Option<(usize, Option<usize>)> {
    let mut depth = 0usize;
    let mut else_r: Option<usize> = None;

    for (r_idx, row) in rows.iter().enumerate().skip(start_r) {
        let text = row_concat_text(row);
        for tok in scan_tokens(&text) {
            match parse_tag(tok.inner) {
                TagKind::EachStart(_) => depth += 1,
                TagKind::EachEnd => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some((r_idx, else_r));
                    }
                }
                TagKind::Else if depth == 1 && r_idx > start_r && else_r.is_none() => {
                    else_r = Some(r_idx);
                }
                _ => {}
            }
        }
    }
    None
}

fn find_matching_table_if_row(rows: &[TableRow], start_r: usize, inverted: bool) -> Option<usize> {
    let mut depth = 0usize;
    for (r_idx, row) in rows.iter().enumerate().skip(start_r) {
        let text = row_concat_text(row);
        for tok in scan_tokens(&text) {
            match parse_tag(tok.inner) {
                TagKind::IfStart(_) | TagKind::UnlessStart(_) => depth += 1,
                TagKind::IfEnd if !inverted => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(r_idx);
                    }
                }
                TagKind::UnlessEnd if inverted => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(r_idx);
                    }
                }
                TagKind::IfEnd | TagKind::UnlessEnd => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }
    None
}

fn strip_row_directive_tokens(row: &mut TableRow, strip_open: bool, strip_close: bool) {
    if strip_open && let Some(first_cell) = row.cells.first_mut() {
        for p in &mut first_cell.paragraphs {
            if strip_first_matching_tag_in_paragraph(p, |tag| {
                matches!(
                    parse_tag(tag),
                    TagKind::EachStart(_) | TagKind::IfStart(_) | TagKind::UnlessStart(_)
                )
            }) {
                break;
            }
        }
    }
    if strip_close && let Some(last_cell) = row.cells.last_mut() {
        for p in last_cell.paragraphs.iter_mut().rev() {
            if strip_last_matching_tag_in_paragraph(p, |tag| {
                matches!(
                    parse_tag(tag),
                    TagKind::EachEnd | TagKind::IfEnd | TagKind::UnlessEnd
                )
            }) {
                break;
            }
        }
    }
}

fn strip_row_else_token(row: &mut TableRow) {
    if let Some(first_cell) = row.cells.first_mut() {
        for p in &mut first_cell.paragraphs {
            if strip_first_matching_tag_in_paragraph(p, |tag| {
                matches!(parse_tag(tag), TagKind::Else)
            }) {
                break;
            }
        }
    }
}

fn strip_first_matching_tag_in_paragraph<F: Fn(&str) -> bool>(p: &mut Paragraph, pred: F) -> bool {
    strip_tag_in_paragraph(p, pred, false)
}

fn strip_last_matching_tag_in_paragraph<F: Fn(&str) -> bool>(p: &mut Paragraph, pred: F) -> bool {
    strip_tag_in_paragraph(p, pred, true)
}

fn strip_tag_in_paragraph<F: Fn(&str) -> bool>(p: &mut Paragraph, pred: F, from_end: bool) -> bool {
    // Coalesce consecutive text runs and strip the matching token while preserving CharShape!
    let old_runs = std::mem::take(&mut p.runs);
    let mut new_runs = Vec::with_capacity(old_runs.len());
    let mut removed = false;

    let mut i = 0usize;
    while i < old_runs.len() {
        if old_runs[i].control.is_some() {
            new_runs.push(old_runs[i].clone());
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < old_runs.len() && old_runs[j].control.is_none() {
            j += 1;
        }
        let seg = &old_runs[i..j];
        if !removed {
            let mut full = String::new();
            let mut byte_cs = Vec::new();
            for r in seg {
                full.push_str(&r.text);
                byte_cs.resize(full.len(), r.char_shape_id);
            }
            let tokens = scan_tokens(&full);
            let target = if from_end {
                tokens.iter().rev().find(|t| pred(t.inner)).copied()
            } else {
                tokens.iter().find(|t| pred(t.inner)).copied()
            };
            if let Some(tok) = target {
                push_styled_literal(&full, &byte_cs, 0, tok.start, &mut new_runs);
                push_styled_literal(&full, &byte_cs, tok.end, full.len(), &mut new_runs);
                removed = true;
                i = j;
                continue;
            }
        }
        new_runs.extend_from_slice(seg);
        i = j;
    }

    p.runs = coalesce_adjacent_text_runs(new_runs);
    removed
}

/// Shifts relative A1-style row references inside cell formulas.
///
/// - `band_start..=band_end`: 0-based row range whose non-`$`-locked references shift by `delta`.
/// - `expand_band`: Optional `(proto_start, proto_end, new_end)` used on rows *below* an expanded
///   `{{#each}}` band so ranges like `=SUM(D2:D2)` automatically expand to `=SUM(D2:D4)`.
fn shift_row_formulas(
    row: &mut TableRow,
    band_start: usize,
    band_end: usize,
    delta: isize,
    expand_band: Option<(usize, usize, usize)>,
) {
    for cell in &mut row.cells {
        if let Some(formula) = &mut cell.formula {
            *formula = shift_formula_string(formula, band_start, band_end, delta, expand_band);
        }
        // Also shift visible formula text in paragraph if cell holds an `=` formula string
        let plain = cell.plain_text();
        if plain.trim().starts_with('=') {
            let shifted =
                shift_formula_string(plain.trim(), band_start, band_end, delta, expand_band);
            if shifted != plain.trim() {
                if cell.formula.is_none() {
                    cell.formula = Some(shifted.clone());
                }
                let cs = cell
                    .paragraphs
                    .first()
                    .and_then(|p| p.runs.first())
                    .map(|r| r.char_shape_id)
                    .unwrap_or(0);
                let ps = cell
                    .paragraphs
                    .first()
                    .map(|p| p.para_shape_id)
                    .unwrap_or(0);
                cell.paragraphs = vec![Paragraph::styled_text(ps, cs, shifted)];
            }
        }
    }
}

/// Rewrites A1 cell references and A1:B2 ranges in a formula string cleanly without touching
/// quoted strings, function names, or `$`-locked absolute row coordinates.
pub(crate) fn shift_formula_string(
    formula: &str,
    band_start: usize,
    band_end: usize,
    delta: isize,
    expand_band: Option<(usize, usize, usize)>,
) -> String {
    let bytes = formula.as_bytes();
    let mut out = String::with_capacity(formula.len() + 8);
    let mut i = 0usize;
    let mut in_quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            out.push(b as char);
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }

        // Only start an A1 reference on a token boundary (not mid-identifier)
        let prev_is_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !prev_is_ident && let Some((ref1, end1)) = parse_a1_ref(formula, i) {
            // Check for range `A1:B2`
            if end1 < bytes.len()
                && bytes[end1] == b':'
                && let Some((ref2, end2)) = parse_a1_ref(formula, end1 + 1)
            {
                let mut r1 = ref1.clone();
                let mut r2 = ref2.clone();
                if let Some((ps, pe, new_end)) = expand_band
                    && !r2.row_abs
                    && r1.row_zero >= ps
                    && r2.row_zero == pe
                {
                    r2.row_zero = new_end;
                } else {
                    r1.apply_shift(band_start, band_end, delta);
                    r2.apply_shift(band_start, band_end, delta);
                }
                out.push_str(&r1.format());
                out.push(':');
                out.push_str(&r2.format());
                i = end2;
                continue;
            }

            // Do not mistake function calls like `LOG10(...)` for a cell ref
            if end1 < bytes.len() && bytes[end1] == b'(' {
                out.push(b as char);
                i += 1;
                continue;
            }

            let mut shifted = ref1;
            shifted.apply_shift(band_start, band_end, delta);
            out.push_str(&shifted.format());
            i = end1;
            continue;
        }

        // Advance one UTF-8 char cleanly
        let Some(ch) = formula[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

#[derive(Debug, Clone)]
struct ParsedA1Ref {
    col_abs: bool,
    col_letters: String,
    row_abs: bool,
    row_zero: usize,
}

impl ParsedA1Ref {
    fn apply_shift(&mut self, band_start: usize, band_end: usize, delta: isize) {
        if !self.row_abs && self.row_zero >= band_start && self.row_zero <= band_end {
            self.row_zero = (self.row_zero as isize + delta).max(0) as usize;
        }
    }

    fn format(&self) -> String {
        format!(
            "{}{}{}{}",
            if self.col_abs { "$" } else { "" },
            self.col_letters,
            if self.row_abs { "$" } else { "" },
            self.row_zero + 1
        )
    }
}

fn parse_a1_ref(s: &str, start: usize) -> Option<(ParsedA1Ref, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    let col_abs = if i < bytes.len() && bytes[i] == b'$' {
        i += 1;
        true
    } else {
        false
    };

    let col_start = i;
    while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
        i += 1;
    }
    let col_len = i - col_start;
    if col_len == 0 || col_len > 3 {
        return None;
    }
    let col_letters = s[col_start..i].to_string();

    let row_abs = if i < bytes.len() && bytes[i] == b'$' {
        i += 1;
        true
    } else {
        false
    };

    let row_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == row_start {
        return None;
    }
    // Must not be followed immediately by an identifier char
    if i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        return None;
    }

    let row_one: usize = s[row_start..i].parse().ok()?;
    if row_one == 0 {
        return None;
    }

    Some((
        ParsedA1Ref {
            col_abs,
            col_letters,
            row_abs,
            row_zero: row_one - 1,
        },
        i,
    ))
}

fn reindex_table_cells(tbl: &mut Table) {
    let total_cols = usize::from(tbl.col_count.max(1));
    let mut occupied = vec![vec![false; total_cols]; tbl.rows.len()];
    for (r_idx, row) in tbl.rows.iter_mut().enumerate() {
        let mut c_cursor = 0usize;
        for cell in &mut row.cells {
            while c_cursor < total_cols && occupied[r_idx][c_cursor] {
                c_cursor += 1;
            }
            cell.row = r_idx as u16;
            cell.col = c_cursor as u16;
            let rs = usize::from(cell.row_span.max(1));
            let cs = usize::from(cell.col_span.max(1));
            for dr in 0..rs {
                for dc in 0..cs {
                    if r_idx + dr < occupied.len() && c_cursor + dc < total_cols {
                        occupied[r_idx + dr][c_cursor + dc] = true;
                    }
                }
            }
            c_cursor += cs;
        }
    }
}

fn recalc_tables_in_paragraphs(
    paragraphs: &mut [Paragraph],
    clock: FormulaClock,
    report: &mut TemplateReport,
) -> Result<()> {
    for p in paragraphs {
        for run in &mut p.runs {
            if let Some(ctrl) = &mut run.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        for row in &mut tbl.rows {
                            for cell in &mut row.cells {
                                recalc_tables_in_paragraphs(&mut cell.paragraphs, clock, report)?;
                            }
                        }
                        let r = recalculate_table_with_clock(tbl, clock)?;
                        report.recalculated_formulas += r.evaluated_cells;
                    }
                    InlineControl::TextBox(tb) => {
                        recalc_tables_in_paragraphs(&mut tb.paragraphs, clock, report)?;
                    }
                    InlineControl::Shape(sh) => {
                        recalc_tables_in_paragraphs(&mut sh.paragraphs, clock, report)?;
                    }
                    InlineControl::Footnote(fn_obj) => {
                        recalc_tables_in_paragraphs(&mut fn_obj.paragraphs, clock, report)?;
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

// ===========================================================================
// BinData Deduplication & Intrinsic Image Dimension / Aspect Fit Math
// ===========================================================================

fn register_bin_data_dedup(bin_data: &mut Vec<BinDataItem>, bytes: &[u8], ext: &str) -> u16 {
    for existing in bin_data.iter() {
        if existing.data.as_slice() == bytes && existing.ext.eq_ignore_ascii_case(ext) {
            return existing.id;
        }
    }
    let next_id = bin_data
        .iter()
        .map(|b| b.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    bin_data.push(BinDataItem {
        id: next_id,
        name: format!("BIN{next_id:04}.{ext}"),
        ext: ext.to_string(),
        data: bytes.to_vec(),
    });
    next_id
}

fn detect_image_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        Some("png")
    } else if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Some("jpg")
    } else if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        Some("gif")
    } else if bytes.len() >= 2 && &bytes[..2] == b"BM" {
        Some("bmp")
    } else {
        None
    }
}

/// Decodes intrinsic `(width_px, height_px)` directly from PNG, JPEG, GIF, or BMP headers.
pub(crate) fn probe_image_dimensions_px(bytes: &[u8]) -> Option<(u32, u32)> {
    // PNG: 8-byte signature + 4B len + "IHDR" + 4B width + 4B height
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // GIF: 6-byte header + u16 LE width + u16 LE height
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // BMP: "BM" + 14B file header + DIB header (width @ 18..22, height @ 22..26)
    if bytes.len() >= 26 && &bytes[..2] == b"BM" {
        let w = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]).unsigned_abs();
        let h = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]).unsigned_abs();
        if w > 0 && h > 0 {
            return Some((w, h));
        }
    }
    // JPEG: scan SOF0/SOF1/SOF2 markers (0xFF 0xC0..0xC2)
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            let seg_len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if matches!(marker, 0xC0..=0xC2) && i + 8 < bytes.len() {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            if seg_len < 2 {
                break;
            }
            i += 2 + seg_len;
        }
    }
    None
}

fn compute_fitted_image_dimensions(
    bytes: &[u8],
    box_w_hu: i32,
    box_h_hu: i32,
    fit: ImageSlotFit,
) -> (i32, i32) {
    let box_w = box_w_hu.max(100) as f64;
    let box_h = box_h_hu.max(100) as f64;
    let Some((px_w, px_h)) = probe_image_dimensions_px(bytes) else {
        return (box_w_hu.max(100), box_h_hu.max(100));
    };
    // 1 px @ 96 DPI = 75 HWPUNIT (7200 / 96)
    let nat_w = f64::from(px_w) * 75.0;
    let nat_h = f64::from(px_h) * 75.0;

    match fit {
        ImageSlotFit::Native => (nat_w.round() as i32, nat_h.round() as i32),
        ImageSlotFit::Stretch => (box_w.round() as i32, box_h.round() as i32),
        ImageSlotFit::Contain => {
            let scale = (box_w / nat_w).min(box_h / nat_h);
            (
                (nat_w * scale).round() as i32,
                (nat_h * scale).round() as i32,
            )
        }
        ImageSlotFit::Cover => {
            let scale = (box_w / nat_w).max(box_h / nat_h);
            (
                (nat_w * scale).round() as i32,
                (nat_h * scale).round() as i32,
            )
        }
    }
}
