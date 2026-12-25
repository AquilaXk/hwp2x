//! Interactive FormObject runtime, schema validation, calc graph, JSON/XML binding & flatten (Wave 17).
//!
//! Modularized into:
//! - [`runtime`]: Interactive [`FormRuntime`] managing all 7 Hancom [`FormObject`](crate::model::FormObject)
//!   controls (`Button`, `CheckBox`, `RadioButton` with mutually exclusive `group_name` coordination,
//!   `ComboBox`, `ListBox`, `Edit`, `ScrollBar`) plus `ClickHere` fields, tab-order focus navigation,
//!   dirty-field tracking, reset-to-defaults, and WASM-safe event log.
//! - [`validation`]: Declarative [`FormSchema`] validator (`Required`, `MinLen`/`MaxLen`,
//!   `NumericRange`, `DateRange`, ReDoS-safe [`BoundedRegex`](crate::document_core::query_optimizer::BoundedRegex),
//!   built-in Korean `KoreanRrn`/`KoreanBrn`/`KoreanPhone`/`Email`/`PostalCode5`), cross-field
//!   conditional rules (`required_if`), and topological calculated-field DAG evaluation with cycle guard.
//! - [`data_bind`]: Bidirectional JSON & ISO 19444 XML/XFDF form-data import/export binding directly
//!   to [`Document`](crate::model::Document), [`DocumentLossless`](crate::model::DocumentLossless),
//!   and [`FormRuntime`].
//! - [`flatten`]: Print-ready form flattening engine ([`flatten_forms`], [`flatten_lossless_forms`])
//!   baking filled form values (`☑`/`☐`, `◉`/`○`, combo/list/edit/password text, `ClickHere` fields)
//!   cleanly into static styled paragraphs/runs for archival PDF/HWPX parity.

pub mod data_bind;
pub mod flatten;
pub mod runtime;
pub mod validation;

#[cfg(test)]
mod tests;

pub use data_bind::{
    BindReport, apply_json_map_to_runtime, export_form_json, export_lossless_form_json,
    export_lossless_xfdf, export_runtime_json, export_runtime_xfdf, export_xfdf, import_form_json,
    import_lossless_form_json, import_lossless_xfdf, import_runtime_json, import_runtime_xfdf,
    import_xfdf, parse_xfdf, runtime_to_json_map, serialize_xfdf,
};
pub use flatten::{
    FlattenOptions, FlattenReport, flatten_forms, flatten_lossless_forms, format_form_object_text,
    format_runtime_field_text,
};
pub use runtime::{
    FormEvent, FormEventKind, FormFieldLocation, FormFieldSource, FormFieldState, FormRuntime,
    FormValue, extract_group_name, extract_tab_order,
};
pub use validation::{
    CalcGraphError, CalcReport, CalculatedField, ConditionalRule, FieldCondition, FormSchema,
    FormValidationIssue, FormValidationReport, SimpleDate, ValidationRule,
    evaluate_calculated_fields, format_calc_number, validate_bounded_regex, validate_email,
    validate_korean_brn, validate_korean_phone, validate_korean_rrn, validate_postal_code5,
};
