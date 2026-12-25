//! Lossless XML byte-span scanner & patcher for `<c:chartSpace>` documents.
//!
//! Records exact UTF-8 byte offsets of chart title text, series names, category `<c:v>` text,
//! and numeric value `<c:v>` text while strictly skipping `<c:extLst>`, `<c:dLbls>`,
//! `<c:trendline>`, `<c:errBars>`, and `<c:dPt>` subtrees so patching modifies ONLY minimal
//! byte ranges and never disturbs Hancom extensions (`ho:hncChartStyle`) or Excel formulas
//! (`<c:f>`).

use crate::error::{Hwp2xError, Result};
use crate::parser::hwpx::header::{attr_str, local_name};
use quick_xml::Reader;
use quick_xml::events::Event;

/// Exact UTF-8 byte range `[start, end)` inside the original `<c:chartSpace>` XML string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteSpan {
    pub start: usize,
    pub end: usize,
}

/// Recorded `<c:pt idx="...">` value text span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointValueSpan {
    pub idx: usize,
    pub text_span: ByteSpan,
    pub current_text: String,
}

/// Byte spans recorded for a single `<c:ser>` element.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SeriesXmlSpans {
    pub ser_idx: usize,
    pub order: usize,
    pub name_span: Option<ByteSpan>,
    pub cat_spans: Vec<PointValueSpan>,
    pub val_spans: Vec<PointValueSpan>,
    pub x_val_spans: Vec<PointValueSpan>,
    pub has_sparse_cat: bool,
    pub has_sparse_val: bool,
    pub has_multi_level_cat: bool,
}

/// Complete byte-span index of editable text nodes inside a `<c:chartSpace>` document.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChartXmlSpans {
    pub title_spans: Vec<ByteSpan>,
    pub series: Vec<SeriesXmlSpans>,
    pub has_up_down_bars: bool,
}

/// Patch specification for [`patch_chart_xml_values`].
#[derive(Debug, Clone, Default)]
pub struct ChartXmlPatch {
    /// Replace chart title text when `Some`.
    pub title: Option<String>,
    /// Replace `(series_position, new_series_name)`.
    pub series_names: Vec<(usize, String)>,
    /// Replace category labels across all series that store `<c:cat>` caches.
    pub categories: Option<Vec<String>>,
    /// Replace numeric values for `(series_position, new_values)`.
    pub series_values: Vec<(usize, Vec<f64>)>,
    /// Replace X numeric values (scatter/bubble) for `(series_position, new_x_values)`.
    pub series_x_values: Vec<(usize, Vec<f64>)>,
}

/// Scan `<c:chartSpace>` XML and record exact byte spans of editable title, series names,
/// categories, and numeric values while skipping extension/annotation subtrees.
pub fn scan_chart_xml_spans(xml: &str) -> Result<ChartXmlSpans> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut spans = ChartXmlSpans::default();
    let mut skip_depth = 0usize;
    let mut in_axis = false;
    let mut in_chart_title = false;
    let mut in_ser = false;
    let mut in_ser_tx = false;
    let mut val_slot = Slot::None;
    let mut cur_ser: Option<SeriesXmlSpans> = None;
    let mut cur_pt_idx: Option<usize> = None;

    let mut open_v_start: Option<usize> = None;
    let mut open_t_start: Option<usize> = None;

    let mut buf = Vec::new();
    loop {
        let ev_start = reader.buffer_position() as usize;
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = local_name(e.name().as_ref());
                let after_tag = reader.buffer_position() as usize;

                if skip_depth > 0 {
                    skip_depth += 1;
                    buf.clear();
                    continue;
                }
                if matches!(
                    name.as_str(),
                    "extLst" | "dLbls" | "trendline" | "errBars" | "dPt"
                ) {
                    skip_depth = 1;
                    buf.clear();
                    continue;
                }

                match name.as_str() {
                    "catAx" | "valAx" | "dateAx" | "serAx" => in_axis = true,
                    "upDownBars" => spans.has_up_down_bars = true,
                    "title" if !in_axis && !in_ser => in_chart_title = true,
                    "ser" => {
                        in_ser = true;
                        let idx = spans.series.len();
                        cur_ser = Some(SeriesXmlSpans {
                            ser_idx: idx,
                            order: idx,
                            ..SeriesXmlSpans::default()
                        });
                    }
                    "tx" if in_ser => in_ser_tx = true,
                    "cat" if in_ser => val_slot = Slot::Cat,
                    "multiLvlStrCache" | "multiLvlStrRef" if in_ser => {
                        if let Some(s) = cur_ser.as_mut() {
                            s.has_multi_level_cat = true;
                        }
                    }
                    "val" | "yVal" if in_ser => val_slot = Slot::Val,
                    "xVal" if in_ser => val_slot = Slot::XVal,
                    "pt" if in_ser && val_slot != Slot::None => {
                        cur_pt_idx = attr_str(&e, "idx").and_then(|s| s.parse::<usize>().ok());
                    }
                    "v" if in_ser && (in_ser_tx || val_slot != Slot::None) => {
                        open_v_start = Some(after_tag);
                    }
                    "t" if in_chart_title || (in_ser && in_ser_tx) => {
                        open_t_start = Some(after_tag);
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                if skip_depth > 0 {
                    buf.clear();
                    continue;
                }
                let name = local_name(e.name().as_ref());
                match name.as_str() {
                    "upDownBars" => spans.has_up_down_bars = true,
                    "idx" if in_ser => {
                        if let Some(v) = attr_str(&e, "val").and_then(|s| s.parse::<usize>().ok())
                            && let Some(s) = cur_ser.as_mut()
                        {
                            s.ser_idx = v;
                        }
                    }
                    "order" if in_ser => {
                        if let Some(v) = attr_str(&e, "val").and_then(|s| s.parse::<usize>().ok())
                            && let Some(s) = cur_ser.as_mut()
                        {
                            s.order = v;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::End(e)) => {
                let name = local_name(e.name().as_ref());
                if skip_depth > 0 {
                    skip_depth -= 1;
                    buf.clear();
                    continue;
                }
                match name.as_str() {
                    "catAx" | "valAx" | "dateAx" | "serAx" => in_axis = false,
                    "title" if in_chart_title => in_chart_title = false,
                    "ser" => {
                        in_ser = false;
                        in_ser_tx = false;
                        val_slot = Slot::None;
                        if let Some(mut s) = cur_ser.take() {
                            s.has_sparse_cat = !is_sequential_indices(&s.cat_spans);
                            s.has_sparse_val = !is_sequential_indices(&s.val_spans);
                            spans.series.push(s);
                        }
                    }
                    "tx" if in_ser => in_ser_tx = false,
                    "cat" | "val" | "yVal" | "xVal" => val_slot = Slot::None,
                    "pt" => cur_pt_idx = None,
                    "v" => {
                        if let Some(start) = open_v_start.take()
                            && start <= ev_start
                            && ev_start <= xml.len()
                        {
                            let span = ByteSpan {
                                start,
                                end: ev_start,
                            };
                            let text = xml[start..ev_start].to_string();
                            if let Some(s) = cur_ser.as_mut() {
                                if in_ser_tx {
                                    if s.name_span.is_none() {
                                        s.name_span = Some(span);
                                    }
                                } else {
                                    let default_idx = match val_slot {
                                        Slot::Cat => s.cat_spans.len(),
                                        Slot::Val => s.val_spans.len(),
                                        Slot::XVal => s.x_val_spans.len(),
                                        Slot::None => 0,
                                    };
                                    let idx = cur_pt_idx.unwrap_or(default_idx);
                                    let entry = PointValueSpan {
                                        idx,
                                        text_span: span,
                                        current_text: text,
                                    };
                                    match val_slot {
                                        Slot::Cat => s.cat_spans.push(entry),
                                        Slot::Val => s.val_spans.push(entry),
                                        Slot::XVal => s.x_val_spans.push(entry),
                                        Slot::None => {}
                                    }
                                }
                            }
                        }
                    }
                    "t" => {
                        if let Some(start) = open_t_start.take()
                            && start <= ev_start
                            && ev_start <= xml.len()
                        {
                            let span = ByteSpan {
                                start,
                                end: ev_start,
                            };
                            if in_chart_title {
                                spans.title_spans.push(span);
                            } else if in_ser
                                && in_ser_tx
                                && let Some(s) = cur_ser.as_mut()
                                && s.name_span.is_none()
                            {
                                s.name_span = Some(span);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(e.into()),
            _ => {}
        }
        buf.clear();
    }

    Ok(spans)
}

/// Losslessly patch series values, categories, series names, and/or chart title inside
/// the original `<c:chartSpace>` XML by replacing ONLY exact byte spans.
///
/// Fails closed if:
/// - Any replacement value is non-finite (`NaN`/`Inf`).
/// - Target series has sparse/non-sequential `<c:pt idx="...">` indices.
/// - Replacement slice length does not match existing point count.
/// - Category patching is attempted on a multi-level category cache (`multiLvlStrCache`).
pub fn patch_chart_xml_values(xml: &str, patch: &ChartXmlPatch) -> Result<String> {
    let spans = scan_chart_xml_spans(xml)?;
    let mut edits: Vec<(ByteSpan, String)> = Vec::new();

    // 1. Chart title edit
    if let Some(new_title) = &patch.title {
        if spans.title_spans.is_empty() {
            return Err(Hwp2xError::InvalidFormat(
                "Chart XML has no editable <c:title> text span".to_string(),
            ));
        }
        edits.push((spans.title_spans[0], xml_escape_text(new_title)));
        for extra in spans.title_spans.iter().skip(1) {
            edits.push((*extra, String::new()));
        }
    }

    // 2. Series name edits
    for (ser_pos, new_name) in &patch.series_names {
        let ser = spans.series.get(*ser_pos).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!("Series index {ser_pos} out of range"))
        })?;
        let name_span = ser.name_span.ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!("Series {ser_pos} has no editable name span"))
        })?;
        edits.push((name_span, xml_escape_text(new_name)));
    }

    // 3. Category edits across all series containing `<c:cat>` caches
    if let Some(new_cats) = &patch.categories {
        let mut patched_any = false;
        for ser in &spans.series {
            if ser.has_multi_level_cat {
                return Err(Hwp2xError::Unsupported(
                    "Refusing to patch multi-level category cache in place".to_string(),
                ));
            }
            if ser.cat_spans.is_empty() {
                continue;
            }
            if ser.has_sparse_cat {
                return Err(Hwp2xError::InvalidFormat(
                    "Refusing to patch sparse/non-sequential category indices".to_string(),
                ));
            }
            if ser.cat_spans.len() != new_cats.len() {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "Category count mismatch: existing {}, patch {}",
                    ser.cat_spans.len(),
                    new_cats.len()
                )));
            }
            for (pt, new_cat) in ser.cat_spans.iter().zip(new_cats.iter()) {
                edits.push((pt.text_span, xml_escape_text(new_cat)));
            }
            patched_any = true;
        }
        if !patched_any {
            return Err(Hwp2xError::InvalidFormat(
                "Chart XML has no editable category spans".to_string(),
            ));
        }
    }

    // 4. Series numeric value edits
    for (ser_pos, new_vals) in &patch.series_values {
        let ser = spans.series.get(*ser_pos).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!("Series index {ser_pos} out of range"))
        })?;
        if ser.has_sparse_val {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Refusing to patch sparse/non-sequential value indices on series {ser_pos}"
            )));
        }
        if ser.val_spans.len() != new_vals.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Value count mismatch on series {ser_pos}: existing {}, patch {}",
                ser.val_spans.len(),
                new_vals.len()
            )));
        }
        for (pt, &v) in ser.val_spans.iter().zip(new_vals.iter()) {
            if !v.is_finite() {
                return Err(Hwp2xError::InvalidFormat(
                    "Refusing to write non-finite (NaN/Inf) value into chart XML".to_string(),
                ));
            }
            edits.push((pt.text_span, format_xml_number(v)));
        }
    }

    // 5. Series X value edits (scatter/bubble)
    for (ser_pos, new_xs) in &patch.series_x_values {
        let ser = spans.series.get(*ser_pos).ok_or_else(|| {
            Hwp2xError::InvalidFormat(format!("Series index {ser_pos} out of range"))
        })?;
        if !is_sequential_indices(&ser.x_val_spans) {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Refusing to patch sparse X value indices on series {ser_pos}"
            )));
        }
        if ser.x_val_spans.len() != new_xs.len() {
            return Err(Hwp2xError::InvalidFormat(format!(
                "X value count mismatch on series {ser_pos}: existing {}, patch {}",
                ser.x_val_spans.len(),
                new_xs.len()
            )));
        }
        for (pt, &v) in ser.x_val_spans.iter().zip(new_xs.iter()) {
            if !v.is_finite() {
                return Err(Hwp2xError::InvalidFormat(
                    "Refusing to write non-finite (NaN/Inf) X value into chart XML".to_string(),
                ));
            }
            edits.push((pt.text_span, format_xml_number(v)));
        }
    }

    // Sort edits by descending byte offset and verify non-overlap
    edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
    for w in edits.windows(2) {
        if w[1].0.end > w[0].0.start {
            return Err(Hwp2xError::InvalidFormat(
                "Overlapping byte spans detected during chart XML patching".to_string(),
            ));
        }
    }

    let mut out = xml.to_string();
    for (span, replacement) in edits {
        if span.end > out.len() || span.start > span.end {
            return Err(Hwp2xError::InvalidFormat(
                "Computed byte span out of bounds".to_string(),
            ));
        }
        out.replace_range(span.start..span.end, &replacement);
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    None,
    Cat,
    Val,
    XVal,
}

fn is_sequential_indices(pts: &[PointValueSpan]) -> bool {
    pts.iter().enumerate().all(|(i, p)| p.idx == i)
}

fn format_xml_number(v: f64) -> String {
    if (v - v.round()).abs() < 1e-12 && v.abs() < 1e15 {
        format!("{:.0}", v.round())
    } else {
        format!("{v}")
    }
}

fn xml_escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}
