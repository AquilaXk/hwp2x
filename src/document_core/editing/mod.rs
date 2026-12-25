//! Rich Find/Replace, Korean Typography/Josa/Number NLP, High-Throughput Mail-Merge &
//! Extended 120+ Spreadsheet Formula Engine (`src/document_core/editing/`).
//!
//! Modularized clean-room Wave 14 editing & NLP subsystem (100% WASM-safe):
//! - [`find_replace`]: Split-run, style-aware, Hangul Choseong & linear-time capture-group
//!   [`BoundedRegex`] Find/Replace engine with single-Undo atomic transaction replacement.
//! - [`korean_nlp`]: Batchim-aware Korean Josa (`조사`) auto-inflector (Hangul, `ㄹ`-batchim
//!   exemption, Arabic numerals, English acronyms), Korean formal Hangul & legal Hanja (`갖은자`)
//!   number/currency converters, and typography normalizer (smart quotes, dashes/ellipsis,
//!   Hancom PUA→NFC, Hangul-Latin spacing).
//! - [`mail_merge`]: RFC 4180 CSV & JSON array parser integrated with
//!   [`crate::dx::template::TemplateEngine`] + Korean NLP filters (`josa`, `ko_currency`,
//!   `ko_number`, `ko_hanja`) and multi-core `std::thread::scope` parallel batch generation
//!   (with `wasm32` single-thread fallback).
//! - [`formulas_ext`]: 70+ additional Financial, Statistical, Lookup, Date & Bitwise functions
//!   extending `table_calc` to 130+ total spreadsheet functions, plus [`NamedRangeMap`] and
//!   cross-table (`Table1!A1:B5`) evaluation.

pub mod find_replace;
pub mod formulas_ext;
pub mod korean_nlp;
pub mod mail_merge;

#[cfg(test)]
mod tests;

pub use find_replace::{
    BoundedRegex, FindMatch, FindMode, FindOptions, FindScope, MatchLocation, RegexMatch,
    ReplaceReport, ReplaceSpec, StyleFilter, find_all, replace_all,
};
pub use formulas_ext::{
    DocumentRecalcReport, NamedRangeMap, NamedRangeTarget, WorkbookContext, eval_formula_ext,
    eval_formula_with_context, is_leap_year, recalculate_document_tables_ext, serial_to_ymd,
    supported_extended_functions, ymd_to_serial,
};
pub use korean_nlp::{
    BatchimKind, TypographyOptions, TypographyReport, attach_josa, compose_hangul_nfc,
    convert_smart_quotes, detect_batchim, format_commas_i64, format_korean_currency,
    format_korean_currency_hanja, normalize_dashes_and_ellipsis, normalize_document_typography,
    normalize_hancom_pua_and_nfc, normalize_hangul_latin_spacing, normalize_typography,
    number_to_korean, number_to_korean_hanja, number_to_korean_natural, replace_josa_placeholders,
    select_josa,
};
pub use mail_merge::{
    CsvOptions, MailMergeBatchOutput, MailMergeOptions, MailMergeOutputFormat,
    MailMergeRecordOutput, MailMergeRecordReport, MailMergeRecordStatus, MailMergeReport,
    parse_csv_records, parse_csv_with_options, parse_json_records, render_template_with_korean_nlp,
    run_mail_merge, run_mail_merge_csv, run_mail_merge_json,
};

use crate::document_core::layout_cache::DirtyRegion;
use crate::document_core::{DocumentCore, DocumentEvent, UndoDelta, UndoEntry};
use crate::error::Result;
use crate::model::Document;

/// Executes an editing mutation against [`DocumentCore`] inside a single atomic Undo frame
/// (honoring nested `active_tx` transactions, revision bumping, redo clearing, layout cache
/// dirty invalidation, and `DocumentEvent::Committed` emission).
pub(crate) fn commit_editing_mutation<T>(
    core: &mut DocumentCore,
    label: &str,
    dirty: DirtyRegion,
    mutate: impl FnOnce(&mut Document) -> Result<T>,
) -> Result<T> {
    if core.active_tx.is_some() {
        let guard = core.document.clone();
        match mutate(&mut core.document) {
            Ok(val) => {
                if let Some(tx) = &mut core.active_tx {
                    tx.dirty = tx.dirty.merge(dirty);
                    tx.command_count += 1;
                }
                return Ok(val);
            }
            Err(err) => {
                core.document = guard;
                return Err(err);
            }
        }
    }

    let snapshot = core.document.clone();
    let result = match mutate(&mut core.document) {
        Ok(val) => val,
        Err(err) => {
            core.document = snapshot;
            return Err(err);
        }
    };

    let rev_before = core.revision;
    core.revision += 1;
    let rev_after = core.revision;
    core.push_undo_entry(UndoEntry {
        label: label.to_string(),
        revision_before: rev_before,
        revision_after: rev_after,
        command_count: 1,
        dirty,
        delta: UndoDelta::FullDocument(Box::new(snapshot)),
    });
    core.redo_stack.clear();
    core.layout_cache.borrow_mut().mark_dirty(dirty);
    core.events.push(DocumentEvent::Committed {
        label: label.to_string(),
        revision: rev_after,
        dirty,
    });
    Ok(result)
}
