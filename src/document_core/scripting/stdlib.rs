//! Host Standard Library for `HwpScript`: [`crate::document_core::DocumentCore`] bindings, Korean NLP
//! (`ko_josa`, `ko_number`), strings, math, collections, and ReDoS-safe [`BoundedRegex`].
//!
//! 100% pure Rust & WASM-safe (zero filesystem/network/clock escape).

use crate::document_core::commands::EditCommand;
use crate::document_core::editing::{
    BoundedRegex, FindOptions, MatchLocation, ReplaceSpec, attach_josa, find_all,
    format_korean_currency, number_to_korean, number_to_korean_hanja, number_to_korean_natural,
    replace_all, select_josa,
};
use crate::document_core::scripting::vm::{HostContext, Value};
use crate::document_core::scripting::{ScriptError, ScriptResult, Span};
use crate::model::{Document, InlineControl, Table};
use std::collections::BTreeMap;

/// Enumerated built-in host function identifier registered into [`super::vm::HwpVm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NativeFnId {
    // Document bindings
    DocSectionCount,
    DocParagraphCount,
    DocGetText,
    DocSetText,
    DocAppendParagraph,
    DocTableCount,
    DocTableRows,
    DocTableCols,
    DocTableGetCell,
    DocTableSetCell,
    DocTableSetFormula,
    DocRecalcTables,
    DocFind,
    DocReplaceAll,
    DocPlainText,
    DocTitle,
    DocAuthor,
    DocGetField,
    DocSetField,

    // Korean NLP bindings
    KoJosa,
    KoSelectJosa,
    KoNumber,
    KoNumberNatural,
    KoNumberHanja,
    KoCurrency,

    // String stdlib
    StrUpper,
    StrLower,
    StrTrim,
    StrSplit,
    StrJoin,
    StrLen,
    StrContains,
    StrReplace,
    StrStartsWith,
    StrEndsWith,
    StrSlice,

    // Math stdlib
    MathRound,
    MathFloor,
    MathCeil,
    MathAbs,
    MathMin,
    MathMax,
    MathSum,

    // Regex stdlib (ReDoS-safe BoundedRegex)
    RegexMatch,
    RegexFindAll,
    RegexReplace,

    // Collection & Core helpers
    Len,
    Push,
    Pop,
    Keys,
    Values,
    HasKey,
    Range,
    ToInt,
    ToFloat,
    ToStr,
    TypeOf,
    Print,
    Assert,
}

impl NativeFnId {
    /// Canonical function identifier exposed in `HwpScript` global scope.
    pub const fn name(self) -> &'static str {
        match self {
            Self::DocSectionCount => "doc_section_count",
            Self::DocParagraphCount => "doc_paragraph_count",
            Self::DocGetText => "doc_get_text",
            Self::DocSetText => "doc_set_text",
            Self::DocAppendParagraph => "doc_append_paragraph",
            Self::DocTableCount => "doc_table_count",
            Self::DocTableRows => "doc_table_rows",
            Self::DocTableCols => "doc_table_cols",
            Self::DocTableGetCell => "doc_table_get_cell",
            Self::DocTableSetCell => "doc_table_set_cell",
            Self::DocTableSetFormula => "doc_table_set_formula",
            Self::DocRecalcTables => "doc_recalc_tables",
            Self::DocFind => "doc_find",
            Self::DocReplaceAll => "doc_replace_all",
            Self::DocPlainText => "doc_plain_text",
            Self::DocTitle => "doc_title",
            Self::DocAuthor => "doc_author",
            Self::DocGetField => "doc_get_field",
            Self::DocSetField => "doc_set_field",

            Self::KoJosa => "ko_josa",
            Self::KoSelectJosa => "ko_select_josa",
            Self::KoNumber => "ko_number",
            Self::KoNumberNatural => "ko_number_natural",
            Self::KoNumberHanja => "ko_number_hanja",
            Self::KoCurrency => "ko_currency",

            Self::StrUpper => "str_upper",
            Self::StrLower => "str_lower",
            Self::StrTrim => "str_trim",
            Self::StrSplit => "str_split",
            Self::StrJoin => "str_join",
            Self::StrLen => "str_len",
            Self::StrContains => "str_contains",
            Self::StrReplace => "str_replace",
            Self::StrStartsWith => "str_starts_with",
            Self::StrEndsWith => "str_ends_with",
            Self::StrSlice => "str_slice",

            Self::MathRound => "math_round",
            Self::MathFloor => "math_floor",
            Self::MathCeil => "math_ceil",
            Self::MathAbs => "math_abs",
            Self::MathMin => "math_min",
            Self::MathMax => "math_max",
            Self::MathSum => "math_sum",

            Self::RegexMatch => "regex_match",
            Self::RegexFindAll => "regex_find_all",
            Self::RegexReplace => "regex_replace",

            Self::Len => "len",
            Self::Push => "push",
            Self::Pop => "pop",
            Self::Keys => "keys",
            Self::Values => "values",
            Self::HasKey => "has_key",
            Self::Range => "range",
            Self::ToInt => "int",
            Self::ToFloat => "float",
            Self::ToStr => "str",
            Self::TypeOf => "type_of",
            Self::Print => "print",
            Self::Assert => "assert",
        }
    }

    /// Complete catalog of all built-in `HwpScript` standard library functions.
    pub const ALL: &'static [NativeFnId] = &[
        Self::DocSectionCount,
        Self::DocParagraphCount,
        Self::DocGetText,
        Self::DocSetText,
        Self::DocAppendParagraph,
        Self::DocTableCount,
        Self::DocTableRows,
        Self::DocTableCols,
        Self::DocTableGetCell,
        Self::DocTableSetCell,
        Self::DocTableSetFormula,
        Self::DocRecalcTables,
        Self::DocFind,
        Self::DocReplaceAll,
        Self::DocPlainText,
        Self::DocTitle,
        Self::DocAuthor,
        Self::DocGetField,
        Self::DocSetField,
        Self::KoJosa,
        Self::KoSelectJosa,
        Self::KoNumber,
        Self::KoNumberNatural,
        Self::KoNumberHanja,
        Self::KoCurrency,
        Self::StrUpper,
        Self::StrLower,
        Self::StrTrim,
        Self::StrSplit,
        Self::StrJoin,
        Self::StrLen,
        Self::StrContains,
        Self::StrReplace,
        Self::StrStartsWith,
        Self::StrEndsWith,
        Self::StrSlice,
        Self::MathRound,
        Self::MathFloor,
        Self::MathCeil,
        Self::MathAbs,
        Self::MathMin,
        Self::MathMax,
        Self::MathSum,
        Self::RegexMatch,
        Self::RegexFindAll,
        Self::RegexReplace,
        Self::Len,
        Self::Push,
        Self::Pop,
        Self::Keys,
        Self::Values,
        Self::HasKey,
        Self::Range,
        Self::ToInt,
        Self::ToFloat,
        Self::ToStr,
        Self::TypeOf,
        Self::Print,
        Self::Assert,
    ];
}

/// Dispatcher and registration table for all `HwpScript` host functions.
pub struct StdlibRegistry;

impl StdlibRegistry {
    /// Registers every built-in function into the VM global table.
    pub fn register_all(globals: &mut BTreeMap<String, Value>) {
        for &id in NativeFnId::ALL {
            globals.insert(id.name().to_string(), Value::NativeFn(id));
        }
    }

    /// Returns the list of all registered host function names.
    pub fn function_names() -> Vec<&'static str> {
        NativeFnId::ALL.iter().map(|id| id.name()).collect()
    }

    /// Invokes a host function with argument validation, fuel charging, and memory bounds checks.
    pub fn invoke(
        id: NativeFnId,
        args: &[Value],
        ctx: &mut HostContext<'_, '_>,
        span: Span,
    ) -> ScriptResult<Value> {
        match id {
            // ── Document Bindings ──
            NativeFnId::DocSectionCount => {
                expect_arity(id, args, 0, span)?;
                let doc = ctx.doc(span)?;
                Ok(Value::Int(doc.document().sections.len() as i64))
            }
            NativeFnId::DocParagraphCount => match args.len() {
                0 => {
                    let doc = ctx.doc(span)?;
                    let total: usize = doc
                        .document()
                        .sections
                        .iter()
                        .map(|s| s.paragraphs.len())
                        .sum();
                    Ok(Value::Int(total as i64))
                }
                1 => {
                    let sec = expect_usize(&args[0], "section", span)?;
                    let doc = ctx.doc(span)?;
                    let section = doc.document().sections.get(sec).ok_or_else(|| {
                        ScriptError::IndexOutOfBounds {
                            index: sec as i64,
                            len: doc.document().sections.len(),
                            span,
                        }
                    })?;
                    Ok(Value::Int(section.paragraphs.len() as i64))
                }
                got => Err(ScriptError::ArityMismatch {
                    name: id.name().to_string(),
                    expected: "0 or 1".to_string(),
                    got,
                    span,
                }),
            },
            NativeFnId::DocGetText => {
                expect_arity(id, args, 2, span)?;
                let sec = expect_usize(&args[0], "section", span)?;
                let para = expect_usize(&args[1], "paragraph", span)?;
                let doc = ctx.doc(span)?;
                let section = doc.document().sections.get(sec).ok_or_else(|| {
                    ScriptError::IndexOutOfBounds {
                        index: sec as i64,
                        len: doc.document().sections.len(),
                        span,
                    }
                })?;
                let p = section
                    .paragraphs
                    .get(para)
                    .ok_or(ScriptError::IndexOutOfBounds {
                        index: para as i64,
                        len: section.paragraphs.len(),
                        span,
                    })?;
                Ok(Value::str_val(p.plain_text()))
            }
            NativeFnId::DocSetText => {
                expect_arity(id, args, 3, span)?;
                let sec = expect_usize(&args[0], "section", span)?;
                let para = expect_usize(&args[1], "paragraph", span)?;
                let text = args[2].display_string();
                let doc = ctx.doc_mut(span)?;
                let existing_char_len = {
                    let section = doc.document().sections.get(sec).ok_or_else(|| {
                        ScriptError::IndexOutOfBounds {
                            index: sec as i64,
                            len: doc.document().sections.len(),
                            span,
                        }
                    })?;
                    let p = section
                        .paragraphs
                        .get(para)
                        .ok_or(ScriptError::IndexOutOfBounds {
                            index: para as i64,
                            len: section.paragraphs.len(),
                            span,
                        })?;
                    p.runs.iter().map(|r| r.text.chars().count()).sum::<usize>()
                };
                doc.execute(EditCommand::ReplaceText {
                    section: sec,
                    paragraph: para,
                    char_offset: 0,
                    char_len: existing_char_len,
                    replacement: text,
                })
                .map_err(|e| ScriptError::Runtime {
                    message: e.to_string(),
                    span,
                })?;
                Ok(Value::Null)
            }
            NativeFnId::DocAppendParagraph => match args.len() {
                1 => {
                    let text = args[0].display_string();
                    let doc = ctx.doc_mut(span)?;
                    let sec_idx = doc.document().sections.len().saturating_sub(1);
                    let para_idx = doc
                        .document()
                        .sections
                        .get(sec_idx)
                        .map_or(0, |s| s.paragraphs.len());
                    doc.execute(EditCommand::InsertParagraph {
                        section: sec_idx,
                        index: para_idx,
                        text,
                    })
                    .map_err(|e| ScriptError::Runtime {
                        message: e.to_string(),
                        span,
                    })?;
                    Ok(Value::Int(para_idx as i64))
                }
                2 => {
                    let sec_idx = expect_usize(&args[0], "section", span)?;
                    let text = args[1].display_string();
                    let doc = ctx.doc_mut(span)?;
                    let para_idx = doc
                        .document()
                        .sections
                        .get(sec_idx)
                        .ok_or_else(|| ScriptError::IndexOutOfBounds {
                            index: sec_idx as i64,
                            len: doc.document().sections.len(),
                            span,
                        })?
                        .paragraphs
                        .len();
                    doc.execute(EditCommand::InsertParagraph {
                        section: sec_idx,
                        index: para_idx,
                        text,
                    })
                    .map_err(|e| ScriptError::Runtime {
                        message: e.to_string(),
                        span,
                    })?;
                    Ok(Value::Int(para_idx as i64))
                }
                got => Err(ScriptError::ArityMismatch {
                    name: id.name().to_string(),
                    expected: "1 or 2".to_string(),
                    got,
                    span,
                }),
            },
            NativeFnId::DocTableCount => {
                expect_arity(id, args, 0, span)?;
                let doc = ctx.doc(span)?;
                let count = collect_table_locations(doc.document()).len();
                Ok(Value::Int(count as i64))
            }
            NativeFnId::DocTableRows => {
                expect_arity(id, args, 1, span)?;
                let tbl_idx = expect_usize(&args[0], "table_index", span)?;
                let doc = ctx.doc(span)?;
                let tbl = get_global_table(doc.document(), tbl_idx, span)?;
                Ok(Value::Int(tbl.rows.len() as i64))
            }
            NativeFnId::DocTableCols => {
                expect_arity(id, args, 1, span)?;
                let tbl_idx = expect_usize(&args[0], "table_index", span)?;
                let doc = ctx.doc(span)?;
                let tbl = get_global_table(doc.document(), tbl_idx, span)?;
                let cols = tbl
                    .rows
                    .first()
                    .map_or(tbl.col_count as usize, |r| r.cells.len());
                Ok(Value::Int(cols as i64))
            }
            NativeFnId::DocTableGetCell => {
                expect_arity(id, args, 3, span)?;
                let tbl_idx = expect_usize(&args[0], "table_index", span)?;
                let row = expect_usize(&args[1], "row", span)?;
                let col = expect_usize(&args[2], "col", span)?;
                let doc = ctx.doc(span)?;
                let tbl = get_global_table(doc.document(), tbl_idx, span)?;
                let cell = tbl.cell(row, col).ok_or_else(|| ScriptError::Runtime {
                    message: format!("Table {tbl_idx} cell ({row}, {col}) out of bounds"),
                    span,
                })?;
                Ok(Value::str_val(cell.plain_text()))
            }
            NativeFnId::DocTableSetCell => {
                expect_arity(id, args, 4, span)?;
                let tbl_idx = expect_usize(&args[0], "table_index", span)?;
                let row = expect_usize(&args[1], "row", span)?;
                let col = expect_usize(&args[2], "col", span)?;
                let text = args[3].display_string();
                let doc = ctx.doc_mut(span)?;
                let loc = locate_global_table(doc.document(), tbl_idx, span)?;
                doc.execute(EditCommand::SetTableCellText {
                    section: loc.section,
                    paragraph: loc.paragraph,
                    table_index: loc.table_index,
                    row,
                    col,
                    text,
                })
                .map_err(|e| ScriptError::Runtime {
                    message: e.to_string(),
                    span,
                })?;
                Ok(Value::Null)
            }
            NativeFnId::DocTableSetFormula => {
                expect_arity(id, args, 4, span)?;
                let tbl_idx = expect_usize(&args[0], "table_index", span)?;
                let row = expect_usize(&args[1], "row", span)?;
                let col = expect_usize(&args[2], "col", span)?;
                let formula = match &args[3] {
                    Value::Null => None,
                    other => Some(other.display_string()),
                };
                let doc = ctx.doc_mut(span)?;
                let loc = locate_global_table(doc.document(), tbl_idx, span)?;
                doc.execute(EditCommand::SetTableCellFormula {
                    section: loc.section,
                    paragraph: loc.paragraph,
                    table_index: loc.table_index,
                    row,
                    col,
                    formula,
                })
                .map_err(|e| ScriptError::Runtime {
                    message: e.to_string(),
                    span,
                })?;
                Ok(Value::Null)
            }
            NativeFnId::DocRecalcTables => {
                expect_arity(id, args, 0, span)?;
                let doc = ctx.doc_mut(span)?;
                let count = collect_table_locations(doc.document()).len();
                doc.execute(EditCommand::RecalculateTables)
                    .map_err(|e| ScriptError::Runtime {
                        message: e.to_string(),
                        span,
                    })?;
                Ok(Value::Int(count as i64))
            }
            NativeFnId::DocFind => {
                expect_arity(id, args, 1, span)?;
                let pattern = expect_str(&args[0], "pattern", span)?;
                let matches = {
                    let doc = ctx.doc(span)?;
                    let opts = FindOptions::regex(pattern);
                    find_all(doc.document(), &opts).map_err(|e| ScriptError::Runtime {
                        message: e.to_string(),
                        span,
                    })?
                };
                ctx.consume_fuel(1 + (matches.len() as u64), span)?;
                let mut out = Vec::with_capacity(matches.len());
                for m in matches {
                    let mut entry = BTreeMap::new();
                    entry.insert("text".to_string(), Value::str_val(m.matched_text));
                    entry.insert("start".to_string(), Value::Int(m.char_start as i64));
                    entry.insert("end".to_string(), Value::Int(m.char_end as i64));
                    match m.location {
                        MatchLocation::Body { section, paragraph } => {
                            entry.insert("kind".to_string(), Value::str_val("body"));
                            entry.insert("section".to_string(), Value::Int(section as i64));
                            entry.insert("paragraph".to_string(), Value::Int(paragraph as i64));
                        }
                        MatchLocation::TableCell {
                            section,
                            paragraph,
                            table_index,
                            row,
                            col,
                            cell_paragraph,
                        } => {
                            entry.insert("kind".to_string(), Value::str_val("table_cell"));
                            entry.insert("section".to_string(), Value::Int(section as i64));
                            entry.insert("paragraph".to_string(), Value::Int(paragraph as i64));
                            entry.insert("table_index".to_string(), Value::Int(table_index as i64));
                            entry.insert("row".to_string(), Value::Int(row as i64));
                            entry.insert("col".to_string(), Value::Int(col as i64));
                            entry.insert(
                                "cell_paragraph".to_string(),
                                Value::Int(cell_paragraph as i64),
                            );
                        }
                        MatchLocation::Header {
                            section,
                            header_index,
                            paragraph,
                        } => {
                            entry.insert("kind".to_string(), Value::str_val("header"));
                            entry.insert("section".to_string(), Value::Int(section as i64));
                            entry.insert(
                                "header_index".to_string(),
                                Value::Int(header_index as i64),
                            );
                            entry.insert("paragraph".to_string(), Value::Int(paragraph as i64));
                        }
                        MatchLocation::Footer {
                            section,
                            footer_index,
                            paragraph,
                        } => {
                            entry.insert("kind".to_string(), Value::str_val("footer"));
                            entry.insert("section".to_string(), Value::Int(section as i64));
                            entry.insert(
                                "footer_index".to_string(),
                                Value::Int(footer_index as i64),
                            );
                            entry.insert("paragraph".to_string(), Value::Int(paragraph as i64));
                        }
                        MatchLocation::Footnote {
                            section,
                            paragraph,
                            footnote_index,
                            note_paragraph,
                            is_endnote,
                        } => {
                            entry.insert(
                                "kind".to_string(),
                                Value::str_val(if is_endnote { "endnote" } else { "footnote" }),
                            );
                            entry.insert("section".to_string(), Value::Int(section as i64));
                            entry.insert("paragraph".to_string(), Value::Int(paragraph as i64));
                            entry.insert(
                                "footnote_index".to_string(),
                                Value::Int(footnote_index as i64),
                            );
                            entry.insert(
                                "note_paragraph".to_string(),
                                Value::Int(note_paragraph as i64),
                            );
                        }
                        MatchLocation::TextBox {
                            section,
                            paragraph,
                            textbox_index,
                            box_paragraph,
                        } => {
                            entry.insert("kind".to_string(), Value::str_val("textbox"));
                            entry.insert("section".to_string(), Value::Int(section as i64));
                            entry.insert("paragraph".to_string(), Value::Int(paragraph as i64));
                            entry.insert(
                                "textbox_index".to_string(),
                                Value::Int(textbox_index as i64),
                            );
                            entry.insert(
                                "box_paragraph".to_string(),
                                Value::Int(box_paragraph as i64),
                            );
                        }
                    }
                    out.push(Value::map(entry));
                }
                Ok(Value::array(out))
            }
            NativeFnId::DocReplaceAll => {
                expect_arity(id, args, 2, span)?;
                let from = expect_str(&args[0], "from", span)?;
                let to = expect_str(&args[1], "to", span)?;
                let report = {
                    let doc = ctx.doc_mut(span)?;
                    replace_all(doc, &FindOptions::literal(from), &ReplaceSpec::literal(to))
                        .map_err(|e| ScriptError::Runtime {
                            message: e.to_string(),
                            span,
                        })?
                };
                ctx.consume_fuel(1 + (report.replacements_made as u64), span)?;
                Ok(Value::Int(report.replacements_made as i64))
            }
            NativeFnId::DocPlainText => {
                expect_arity(id, args, 0, span)?;
                let doc = ctx.doc(span)?;
                Ok(Value::str_val(doc.to_plain_text()))
            }
            NativeFnId::DocTitle => {
                expect_arity(id, args, 0, span)?;
                let doc = ctx.doc(span)?;
                Ok(Value::str_val(doc.document().summary.title.clone()))
            }
            NativeFnId::DocAuthor => {
                expect_arity(id, args, 0, span)?;
                let doc = ctx.doc(span)?;
                Ok(Value::str_val(doc.document().summary.author.clone()))
            }
            NativeFnId::DocGetField => {
                expect_arity(id, args, 1, span)?;
                let name = expect_str(&args[0], "name", span)?;
                let doc = ctx.doc(span)?;
                Ok(doc.get_field_text(name).map_or(Value::Null, Value::str_val))
            }
            NativeFnId::DocSetField => {
                expect_arity(id, args, 2, span)?;
                let name = expect_str(&args[0], "name", span)?.to_string();
                let text = args[1].display_string();
                let doc = ctx.doc_mut(span)?;
                doc.execute(EditCommand::PutFieldText { name, text })
                    .map_err(|e| ScriptError::Runtime {
                        message: e.to_string(),
                        span,
                    })?;
                Ok(Value::Null)
            }

            // ── Korean NLP Bindings ──
            NativeFnId::KoJosa => {
                expect_arity(id, args, 2, span)?;
                let noun = args[0].display_string();
                let pattern = expect_str(&args[1], "pattern", span)?;
                Ok(Value::str_val(attach_josa(&noun, pattern)))
            }
            NativeFnId::KoSelectJosa => {
                expect_arity(id, args, 2, span)?;
                let noun = args[0].display_string();
                let pattern = expect_str(&args[1], "pattern", span)?;
                Ok(Value::str_val(select_josa(&noun, pattern)))
            }
            NativeFnId::KoNumber => {
                expect_arity(id, args, 1, span)?;
                let n = expect_integer_like(&args[0], "n", span)?;
                Ok(Value::str_val(number_to_korean(n)))
            }
            NativeFnId::KoNumberNatural => {
                expect_arity(id, args, 1, span)?;
                let n = expect_integer_like(&args[0], "n", span)?;
                Ok(Value::str_val(number_to_korean_natural(n)))
            }
            NativeFnId::KoNumberHanja => {
                expect_arity(id, args, 1, span)?;
                let n = expect_integer_like(&args[0], "n", span)?;
                Ok(Value::str_val(number_to_korean_hanja(n)))
            }
            NativeFnId::KoCurrency => {
                expect_arity(id, args, 1, span)?;
                let n = expect_integer_like(&args[0], "n", span)?;
                Ok(Value::str_val(format_korean_currency(n)))
            }

            // ── String Stdlib ──
            NativeFnId::StrUpper => {
                expect_arity(id, args, 1, span)?;
                let s = expect_str(&args[0], "s", span)?;
                Ok(Value::str_val(s.to_uppercase()))
            }
            NativeFnId::StrLower => {
                expect_arity(id, args, 1, span)?;
                let s = expect_str(&args[0], "s", span)?;
                Ok(Value::str_val(s.to_lowercase()))
            }
            NativeFnId::StrTrim => {
                expect_arity(id, args, 1, span)?;
                let s = expect_str(&args[0], "s", span)?;
                Ok(Value::str_val(s.trim().to_string()))
            }
            NativeFnId::StrSplit => {
                expect_arity(id, args, 2, span)?;
                let s = expect_str(&args[0], "s", span)?;
                let sep = expect_str(&args[1], "sep", span)?;
                let parts: Vec<Value> = if sep.is_empty() {
                    s.chars().map(|c| Value::str_val(c.to_string())).collect()
                } else {
                    s.split(sep).map(Value::str_val).collect()
                };
                ctx.consume_fuel(1 + (parts.len() as u64 / 16), span)?;
                Ok(Value::array(parts))
            }
            NativeFnId::StrJoin => {
                expect_arity(id, args, 2, span)?;
                let sep = expect_str(&args[1], "sep", span)?;
                let Value::Array(arr) = &args[0] else {
                    return Err(ScriptError::TypeError {
                        message: format!(
                            "str_join expects array as first argument, got {}",
                            args[0].type_name()
                        ),
                        span,
                    });
                };
                let borrowed = arr.borrow();
                let mut out = String::new();
                for (i, item) in borrowed.iter().enumerate() {
                    if i > 0 {
                        out.push_str(sep);
                    }
                    let piece = item.display_string();
                    ctx.check_alloc(out.len().saturating_add(piece.len()), span)?;
                    out.push_str(&piece);
                }
                ctx.consume_fuel(1 + (borrowed.len() as u64 / 16), span)?;
                Ok(Value::str_val(out))
            }
            NativeFnId::StrLen => {
                expect_arity(id, args, 1, span)?;
                let s = expect_str(&args[0], "s", span)?;
                Ok(Value::Int(s.chars().count() as i64))
            }
            NativeFnId::StrContains => {
                expect_arity(id, args, 2, span)?;
                let s = expect_str(&args[0], "s", span)?;
                let sub = expect_str(&args[1], "sub", span)?;
                Ok(Value::Bool(s.contains(sub)))
            }
            NativeFnId::StrReplace => {
                expect_arity(id, args, 3, span)?;
                let s = expect_str(&args[0], "s", span)?;
                let from = expect_str(&args[1], "from", span)?;
                let to = expect_str(&args[2], "to", span)?;
                if from.is_empty() {
                    return Ok(Value::str_val(s));
                }
                let matches = s.matches(from).count();
                let est = s
                    .len()
                    .saturating_sub(matches.saturating_mul(from.len()))
                    .saturating_add(matches.saturating_mul(to.len()));
                ctx.check_alloc(est, span)?;
                Ok(Value::str_val(s.replace(from, to)))
            }
            NativeFnId::StrStartsWith => {
                expect_arity(id, args, 2, span)?;
                let s = expect_str(&args[0], "s", span)?;
                let prefix = expect_str(&args[1], "prefix", span)?;
                Ok(Value::Bool(s.starts_with(prefix)))
            }
            NativeFnId::StrEndsWith => {
                expect_arity(id, args, 2, span)?;
                let s = expect_str(&args[0], "s", span)?;
                let suffix = expect_str(&args[1], "suffix", span)?;
                Ok(Value::Bool(s.ends_with(suffix)))
            }
            NativeFnId::StrSlice => {
                if args.len() != 2 && args.len() != 3 {
                    return Err(ScriptError::ArityMismatch {
                        name: id.name().to_string(),
                        expected: "2 or 3".to_string(),
                        got: args.len(),
                        span,
                    });
                }
                let s = expect_str(&args[0], "s", span)?;
                let chars: Vec<char> = s.chars().collect();
                let len = chars.len() as i64;
                let start_raw = expect_i64(&args[1], "start", span)?;
                let end_raw = if args.len() == 3 {
                    expect_i64(&args[2], "end", span)?
                } else {
                    len
                };
                let start = clamp_slice_idx(start_raw, len);
                let end = clamp_slice_idx(end_raw, len).max(start);
                let sliced: String = chars[start..end].iter().collect();
                Ok(Value::str_val(sliced))
            }

            // ── Math Stdlib ──
            NativeFnId::MathRound => match args.len() {
                1 => {
                    let x = expect_f64(&args[0], "x", span)?;
                    Ok(float_to_int_or_float(x.round()))
                }
                2 => {
                    let x = expect_f64(&args[0], "x", span)?;
                    let digits = expect_i64(&args[1], "digits", span)?.clamp(-12, 12) as i32;
                    let factor = 10f64.powi(digits);
                    Ok(Value::Float((x * factor).round() / factor))
                }
                got => Err(ScriptError::ArityMismatch {
                    name: id.name().to_string(),
                    expected: "1 or 2".to_string(),
                    got,
                    span,
                }),
            },
            NativeFnId::MathFloor => {
                expect_arity(id, args, 1, span)?;
                let x = expect_f64(&args[0], "x", span)?;
                Ok(float_to_int_or_float(x.floor()))
            }
            NativeFnId::MathCeil => {
                expect_arity(id, args, 1, span)?;
                let x = expect_f64(&args[0], "x", span)?;
                Ok(float_to_int_or_float(x.ceil()))
            }
            NativeFnId::MathAbs => {
                expect_arity(id, args, 1, span)?;
                match &args[0] {
                    Value::Int(n) => {
                        n.checked_abs()
                            .map(Value::Int)
                            .ok_or_else(|| ScriptError::Runtime {
                                message: "Integer abs overflow".to_string(),
                                span,
                            })
                    }
                    Value::Float(f) => Ok(Value::Float(f.abs())),
                    other => Err(ScriptError::TypeError {
                        message: format!("math_abs expects number, got {}", other.type_name()),
                        span,
                    }),
                }
            }
            NativeFnId::MathMin => eval_min_max(id, args, true, span),
            NativeFnId::MathMax => eval_min_max(id, args, false, span),
            NativeFnId::MathSum => eval_sum(id, args, span),

            // ── ReDoS-safe BoundedRegex Stdlib ──
            NativeFnId::RegexMatch => {
                expect_arity(id, args, 2, span)?;
                let pat = expect_str(&args[0], "pattern", span)?;
                let text = expect_str(&args[1], "text", span)?;
                ctx.consume_fuel(1 + ((pat.len() + text.len()) as u64 / 32), span)?;
                let re = BoundedRegex::compile(pat, false).map_err(|e| ScriptError::Runtime {
                    message: e.to_string(),
                    span,
                })?;
                let chars: Vec<char> = text.chars().collect();
                Ok(Value::Bool(re.find_at(&chars, 0).is_some()))
            }
            NativeFnId::RegexFindAll => {
                expect_arity(id, args, 2, span)?;
                let pat = expect_str(&args[0], "pattern", span)?;
                let text = expect_str(&args[1], "text", span)?;
                ctx.consume_fuel(1 + ((pat.len() + text.len()) as u64 / 32), span)?;
                let re = BoundedRegex::compile(pat, false).map_err(|e| ScriptError::Runtime {
                    message: e.to_string(),
                    span,
                })?;
                let chars: Vec<char> = text.chars().collect();
                let hits = re.find_all_chars(&chars);
                let mut out = Vec::with_capacity(hits.len());
                for m in hits {
                    let s: String = chars[m.start..m.end].iter().collect();
                    out.push(Value::str_val(s));
                }
                Ok(Value::array(out))
            }
            NativeFnId::RegexReplace => {
                expect_arity(id, args, 3, span)?;
                let pat = expect_str(&args[0], "pattern", span)?;
                let text = expect_str(&args[1], "text", span)?;
                let repl = expect_str(&args[2], "replacement", span)?;
                ctx.consume_fuel(1 + ((pat.len() + text.len()) as u64 / 32), span)?;
                let re = BoundedRegex::compile(pat, false).map_err(|e| ScriptError::Runtime {
                    message: e.to_string(),
                    span,
                })?;
                let chars: Vec<char> = text.chars().collect();
                let hits = re.find_all_chars(&chars);
                let mut out = String::with_capacity(text.len());
                let mut cursor = 0usize;
                for m in hits {
                    if m.start > cursor {
                        for &c in &chars[cursor..m.start] {
                            out.push(c);
                        }
                    }
                    let captures: Vec<Option<String>> = m
                        .groups
                        .iter()
                        .map(|g| g.map(|(a, b)| chars[a..b].iter().collect()))
                        .collect();
                    let expanded = BoundedRegex::expand_replacement(repl, &captures);
                    ctx.check_alloc(out.len().saturating_add(expanded.len()), span)?;
                    out.push_str(&expanded);
                    cursor = m.end;
                }
                if cursor < chars.len() {
                    for &c in &chars[cursor..] {
                        out.push(c);
                    }
                }
                Ok(Value::str_val(out))
            }

            // ── Collections & Core Helpers ──
            NativeFnId::Len => {
                expect_arity(id, args, 1, span)?;
                let len = match &args[0] {
                    Value::Str(s) => s.chars().count(),
                    Value::Array(a) => a.borrow().len(),
                    Value::Map(m) => m.borrow().len(),
                    other => {
                        return Err(ScriptError::TypeError {
                            message: format!("len() unsupported for type {}", other.type_name()),
                            span,
                        });
                    }
                };
                Ok(Value::Int(len as i64))
            }
            NativeFnId::Push => {
                expect_arity(id, args, 2, span)?;
                let Value::Array(arr) = &args[0] else {
                    return Err(ScriptError::TypeError {
                        message: format!(
                            "push() expects array as first argument, got {}",
                            args[0].type_name()
                        ),
                        span,
                    });
                };
                let mut borrowed = arr.borrow_mut();
                borrowed.push(args[1].clone());
                Ok(Value::Int(borrowed.len() as i64))
            }
            NativeFnId::Pop => {
                expect_arity(id, args, 1, span)?;
                let Value::Array(arr) = &args[0] else {
                    return Err(ScriptError::TypeError {
                        message: format!("pop() expects array, got {}", args[0].type_name()),
                        span,
                    });
                };
                Ok(arr.borrow_mut().pop().unwrap_or(Value::Null))
            }
            NativeFnId::Keys => {
                expect_arity(id, args, 1, span)?;
                let Value::Map(map) = &args[0] else {
                    return Err(ScriptError::TypeError {
                        message: format!("keys() expects map, got {}", args[0].type_name()),
                        span,
                    });
                };
                let keys: Vec<Value> = map
                    .borrow()
                    .keys()
                    .map(|k| Value::str_val(k.clone()))
                    .collect();
                Ok(Value::array(keys))
            }
            NativeFnId::Values => {
                expect_arity(id, args, 1, span)?;
                let Value::Map(map) = &args[0] else {
                    return Err(ScriptError::TypeError {
                        message: format!("values() expects map, got {}", args[0].type_name()),
                        span,
                    });
                };
                let vals: Vec<Value> = map.borrow().values().cloned().collect();
                Ok(Value::array(vals))
            }
            NativeFnId::HasKey => {
                expect_arity(id, args, 2, span)?;
                let Value::Map(map) = &args[0] else {
                    return Err(ScriptError::TypeError {
                        message: format!("has_key() expects map, got {}", args[0].type_name()),
                        span,
                    });
                };
                let key = expect_str(&args[1], "key", span)?;
                Ok(Value::Bool(map.borrow().contains_key(key)))
            }
            NativeFnId::Range => {
                let (start, end, step) = match args.len() {
                    1 => (0, expect_i64(&args[0], "end", span)?, 1),
                    2 => (
                        expect_i64(&args[0], "start", span)?,
                        expect_i64(&args[1], "end", span)?,
                        1,
                    ),
                    3 => (
                        expect_i64(&args[0], "start", span)?,
                        expect_i64(&args[1], "end", span)?,
                        expect_i64(&args[2], "step", span)?,
                    ),
                    got => {
                        return Err(ScriptError::ArityMismatch {
                            name: id.name().to_string(),
                            expected: "1..=3".to_string(),
                            got,
                            span,
                        });
                    }
                };
                if step == 0 {
                    return Err(ScriptError::Runtime {
                        message: "range() step cannot be 0".to_string(),
                        span,
                    });
                }
                let mut items = Vec::new();
                let mut cur = start;
                while (step > 0 && cur < end) || (step < 0 && cur > end) {
                    ctx.consume_fuel(1, span)?;
                    items.push(Value::Int(cur));
                    ctx.check_alloc(items.len().saturating_mul(32), span)?;
                    let Some(next) = cur.checked_add(step) else {
                        break;
                    };
                    cur = next;
                }
                Ok(Value::array(items))
            }
            NativeFnId::ToInt => {
                expect_arity(id, args, 1, span)?;
                match &args[0] {
                    Value::Int(n) => Ok(Value::Int(*n)),
                    Value::Float(f) => {
                        if !f.is_finite() {
                            return Err(ScriptError::Runtime {
                                message: "Cannot convert non-finite float to int".to_string(),
                                span,
                            });
                        }
                        Ok(Value::Int(*f as i64))
                    }
                    Value::Bool(b) => Ok(Value::Int(i64::from(*b))),
                    Value::Str(s) => {
                        let cleaned = s.trim().replace(',', "");
                        if let Ok(i) = cleaned.parse::<i64>() {
                            Ok(Value::Int(i))
                        } else if let Ok(f) = cleaned.parse::<f64>()
                            && f.is_finite()
                        {
                            Ok(Value::Int(f as i64))
                        } else {
                            Err(ScriptError::Runtime {
                                message: format!("Cannot parse '{s}' as int"),
                                span,
                            })
                        }
                    }
                    other => Err(ScriptError::TypeError {
                        message: format!("Cannot convert {} to int", other.type_name()),
                        span,
                    }),
                }
            }
            NativeFnId::ToFloat => {
                expect_arity(id, args, 1, span)?;
                match &args[0] {
                    Value::Int(n) => Ok(Value::Float(*n as f64)),
                    Value::Float(f) => Ok(Value::Float(*f)),
                    Value::Bool(b) => Ok(Value::Float(if *b { 1.0 } else { 0.0 })),
                    Value::Str(s) => {
                        let cleaned = s.trim().replace(',', "");
                        cleaned
                            .parse::<f64>()
                            .map(Value::Float)
                            .map_err(|_| ScriptError::Runtime {
                                message: format!("Cannot parse '{s}' as float"),
                                span,
                            })
                    }
                    other => Err(ScriptError::TypeError {
                        message: format!("Cannot convert {} to float", other.type_name()),
                        span,
                    }),
                }
            }
            NativeFnId::ToStr => {
                expect_arity(id, args, 1, span)?;
                Ok(Value::str_val(args[0].display_string()))
            }
            NativeFnId::TypeOf => {
                expect_arity(id, args, 1, span)?;
                Ok(Value::str_val(args[0].type_name()))
            }
            NativeFnId::Print => {
                let line = args
                    .iter()
                    .map(Value::display_string)
                    .collect::<Vec<_>>()
                    .join(" ");
                ctx.emit_output(line);
                Ok(Value::Null)
            }
            NativeFnId::Assert => {
                if args.is_empty() || args.len() > 2 {
                    return Err(ScriptError::ArityMismatch {
                        name: id.name().to_string(),
                        expected: "1 or 2".to_string(),
                        got: args.len(),
                        span,
                    });
                }
                if !args[0].is_truthy() {
                    let msg = if args.len() == 2 {
                        args[1].display_string()
                    } else {
                        "Assertion failed".to_string()
                    };
                    return Err(ScriptError::Runtime { message: msg, span });
                }
                Ok(Value::Null)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Document Table Indexing Helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct GlobalTableLoc {
    section: usize,
    paragraph: usize,
    table_index: usize,
}

fn collect_table_locations(doc: &Document) -> Vec<GlobalTableLoc> {
    let mut locs = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, para) in sec.paragraphs.iter().enumerate() {
            let mut local_tbl = 0usize;
            for run in &para.runs {
                if matches!(run.control, Some(InlineControl::Table(_))) {
                    locs.push(GlobalTableLoc {
                        section: s_idx,
                        paragraph: p_idx,
                        table_index: local_tbl,
                    });
                    local_tbl += 1;
                }
            }
        }
    }
    locs
}

fn locate_global_table(doc: &Document, tbl_idx: usize, span: Span) -> ScriptResult<GlobalTableLoc> {
    let locs = collect_table_locations(doc);
    locs.get(tbl_idx)
        .copied()
        .ok_or(ScriptError::IndexOutOfBounds {
            index: tbl_idx as i64,
            len: locs.len(),
            span,
        })
}

fn get_global_table(doc: &Document, tbl_idx: usize, span: Span) -> ScriptResult<&Table> {
    let loc = locate_global_table(doc, tbl_idx, span)?;
    doc.sections[loc.section].paragraphs[loc.paragraph]
        .tables()
        .nth(loc.table_index)
        .ok_or_else(|| ScriptError::Runtime {
            message: format!("Table {tbl_idx} not found"),
            span,
        })
}

// ---------------------------------------------------------------------------
// Argument Extraction & Math Helpers
// ---------------------------------------------------------------------------

fn expect_arity(id: NativeFnId, args: &[Value], expected: usize, span: Span) -> ScriptResult<()> {
    if args.len() != expected {
        return Err(ScriptError::ArityMismatch {
            name: id.name().to_string(),
            expected: expected.to_string(),
            got: args.len(),
            span,
        });
    }
    Ok(())
}

fn expect_str<'a>(val: &'a Value, arg_name: &str, span: Span) -> ScriptResult<&'a str> {
    val.as_str().ok_or_else(|| ScriptError::TypeError {
        message: format!("Expected string for '{arg_name}', got {}", val.type_name()),
        span,
    })
}

fn expect_i64(val: &Value, arg_name: &str, span: Span) -> ScriptResult<i64> {
    val.as_int().ok_or_else(|| ScriptError::TypeError {
        message: format!("Expected int for '{arg_name}', got {}", val.type_name()),
        span,
    })
}

fn expect_usize(val: &Value, arg_name: &str, span: Span) -> ScriptResult<usize> {
    let n = expect_i64(val, arg_name, span)?;
    usize::try_from(n).map_err(|_| ScriptError::IndexOutOfBounds {
        index: n,
        len: 0,
        span,
    })
}

fn expect_f64(val: &Value, arg_name: &str, span: Span) -> ScriptResult<f64> {
    val.as_float().ok_or_else(|| ScriptError::TypeError {
        message: format!("Expected number for '{arg_name}', got {}", val.type_name()),
        span,
    })
}

fn expect_integer_like(val: &Value, arg_name: &str, span: Span) -> ScriptResult<i64> {
    match val {
        Value::Int(n) => Ok(*n),
        Value::Float(f) if f.is_finite() => Ok(f.round() as i64),
        other => Err(ScriptError::TypeError {
            message: format!(
                "Expected integer for '{arg_name}', got {}",
                other.type_name()
            ),
            span,
        }),
    }
}

fn float_to_int_or_float(v: f64) -> Value {
    if v.is_finite() && v >= (i64::MIN as f64) && v <= (i64::MAX as f64) {
        Value::Int(v as i64)
    } else {
        Value::Float(v)
    }
}

fn clamp_slice_idx(idx: i64, len: i64) -> usize {
    let adjusted = if idx < 0 { len + idx } else { idx };
    adjusted.clamp(0, len) as usize
}

fn collect_numeric_args(id: NativeFnId, args: &[Value], span: Span) -> ScriptResult<Vec<Value>> {
    if args.is_empty() {
        return Err(ScriptError::ArityMismatch {
            name: id.name().to_string(),
            expected: "at least 1".to_string(),
            got: 0,
            span,
        });
    }
    if args.len() == 1
        && let Value::Array(arr) = &args[0]
    {
        return Ok(arr.borrow().clone());
    }
    Ok(args.to_vec())
}

fn eval_min_max(id: NativeFnId, args: &[Value], is_min: bool, span: Span) -> ScriptResult<Value> {
    let items = collect_numeric_args(id, args, span)?;
    if items.is_empty() {
        return Ok(Value::Null);
    }
    let mut best = items[0].clone();
    let mut best_f = expect_f64(&best, "item", span)?;
    for item in items.into_iter().skip(1) {
        let f = expect_f64(&item, "item", span)?;
        let better = if is_min { f < best_f } else { f > best_f };
        if better {
            best = item;
            best_f = f;
        }
    }
    Ok(best)
}

fn eval_sum(id: NativeFnId, args: &[Value], span: Span) -> ScriptResult<Value> {
    let items = collect_numeric_args(id, args, span)?;
    let mut int_sum: i64 = 0;
    let mut float_sum: f64 = 0.0;
    let mut has_float = false;
    for item in items {
        match item {
            Value::Int(n) => {
                if has_float {
                    float_sum += n as f64;
                } else if let Some(next) = int_sum.checked_add(n) {
                    int_sum = next;
                } else {
                    has_float = true;
                    float_sum = (int_sum as f64) + (n as f64);
                }
            }
            Value::Float(f) => {
                if !has_float {
                    has_float = true;
                    float_sum = int_sum as f64;
                }
                float_sum += f;
            }
            other => {
                return Err(ScriptError::TypeError {
                    message: format!("math_sum expects numbers, got {}", other.type_name()),
                    span,
                });
            }
        }
    }
    Ok(if has_float {
        Value::Float(float_sum)
    } else {
        Value::Int(int_sum)
    })
}
