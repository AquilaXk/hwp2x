//! Unified OLE2 chart extractor supporting both modern `OOXMLChartContents` (ZIP/XML)
//! and legacy Hancom/VisualTools `Contents` (`VtChart 6` + `VtDataGrid`) binary archives,
//! lowering both into unified [`ChartModel`] and renderer-neutral [`OleChartIr`] JSON.

use crate::error::{Hwp2xError, Result};
use crate::ooxml_chart::parser::parse_chart_model;
use crate::ooxml_chart::types::*;
use crate::units::ColorRef;
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read};

const OLE2_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
const MAX_VT_GRID_CELLS: usize = 16_384;
const MAX_VT_STRING_LEN: usize = 8_192;
const MAX_VT_OBJECTS: usize = 32_768;

/// Detected layout of an OLE2 chart container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OleChartLayout {
    OoxmlXml,
    OoxmlZip,
    LegacyVtChart,
    PreviewOnly,
    Unsupported,
}

/// Structured probe diagnostics for an OLE chart container or `Contents` stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OleChartProbe {
    pub layout: OleChartLayout,
    pub contents_len: usize,
    pub has_ooxml: bool,
    pub has_vt_chart: bool,
    pub has_vt_data_grid: bool,
    pub has_vt_chart_title: bool,
    pub has_chart_obj: bool,
    pub has_ole_pres: bool,
    pub vt_chart_version: Option<u16>,
    pub error_code: Option<String>,
}

/// Orientation of series within a `VtDataGrid` matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeriesAxis {
    Rows,
    Columns,
}

/// Provenance explaining how [`SeriesAxis`] was determined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SeriesAxisEvidence {
    AuthoritativeMetadata,
    EchoedLabels,
    DefaultConvention,
}

/// Single series in the renderer-neutral OLE Chart JSON IR.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OleChartIrSeries {
    pub name: String,
    pub values: Vec<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

/// Renderer-neutral OLE Chart JSON IR for downstream inspection, CSV export, and tooling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OleChartIr {
    pub schema: String,
    pub version: u32,
    pub chart_type: String,
    pub title: String,
    pub categories: Vec<String>,
    pub series: Vec<OleChartIrSeries>,
    pub series_axis: SeriesAxis,
    pub series_axis_evidence: SeriesAxisEvidence,
    pub source: String,
}

/// Result of extracting a chart from an OLE2 container.
#[derive(Debug, Clone)]
pub struct OleChartExtraction {
    pub model: ChartModel,
    pub ir: OleChartIr,
    pub probe: OleChartProbe,
    /// Raw OOXML XML if the chart came from `OOXMLChartContents`.
    pub ooxml_xml: Option<String>,
}

/// Probe a legacy `Contents` byte slice deterministically without panicking.
pub fn probe_legacy_contents(bytes: &[u8]) -> OleChartProbe {
    if bytes.is_empty() {
        return OleChartProbe {
            layout: OleChartLayout::Unsupported,
            contents_len: 0,
            has_ooxml: false,
            has_vt_chart: false,
            has_vt_data_grid: false,
            has_vt_chart_title: false,
            has_chart_obj: false,
            has_ole_pres: false,
            vt_chart_version: None,
            error_code: Some("EMPTY_CONTENTS".to_string()),
        };
    }
    if bytes.len() < 32 {
        return OleChartProbe {
            layout: OleChartLayout::Unsupported,
            contents_len: bytes.len(),
            has_ooxml: false,
            has_vt_chart: false,
            has_vt_data_grid: false,
            has_vt_chart_title: false,
            has_chart_obj: false,
            has_ole_pres: false,
            vt_chart_version: None,
            error_code: Some("CONTENTS_TOO_SHORT".to_string()),
        };
    }

    let vt_chart_pos = find_bytes(bytes, b"VtChart\0");
    let has_vt_chart = vt_chart_pos.is_some();
    let has_vt_data_grid = find_bytes(bytes, b"VtDataGrid\0").is_some();
    let has_vt_chart_title = find_bytes(bytes, b"VtChartTitle\0").is_some();
    let has_chart_obj = find_bytes(bytes, b"ChartOBJ").is_some();

    let vt_chart_version = vt_chart_pos.and_then(|pos| {
        let off = pos.checked_add(8)?;
        read_u16_le(bytes, off)
    });

    let (layout, error_code) = if has_vt_chart && has_vt_data_grid {
        (OleChartLayout::LegacyVtChart, None)
    } else {
        (
            OleChartLayout::Unsupported,
            Some("UNSUPPORTED_CONTENTS_LAYOUT".to_string()),
        )
    };

    OleChartProbe {
        layout,
        contents_len: bytes.len(),
        has_ooxml: false,
        has_vt_chart,
        has_vt_data_grid,
        has_vt_chart_title,
        has_chart_obj,
        has_ole_pres: false,
        vt_chart_version,
        error_code,
    }
}

/// Extract a chart from an HWP 5.0 `BinData/*.OLE` container, routing in priority order:
/// 1. `OOXMLChartContents` (raw XML or ZIP archive)
/// 2. Legacy `Contents` (`VtChart 6` + `VtDataGrid` binary archive)
/// 3. Fail-closed with structured probe diagnostics (signaling `OlePres000` preview availability).
pub fn extract_chart_from_ole(raw_ole: &[u8]) -> Result<OleChartExtraction> {
    if raw_ole.is_empty() {
        return Err(Hwp2xError::InvalidFormat("EMPTY_CONTENTS".to_string()));
    }

    // Hancom often prefixes BinData/*.OLE with a 4-byte little-endian length.
    let ole_slice = if raw_ole.len() > 12 && raw_ole[4..12] == OLE2_MAGIC {
        &raw_ole[4..]
    } else {
        raw_ole
    };

    if ole_slice.len() >= 8 && ole_slice.starts_with(&OLE2_MAGIC) {
        let cursor = Cursor::new(ole_slice);
        if let Ok(mut comp) = cfb::CompoundFile::open(cursor) {
            let has_ole_pres = read_cfb_stream(&mut comp, "/\x02OlePres000").is_some()
                || read_cfb_stream(&mut comp, "/OlePres000").is_some();

            // 1. OOXMLChartContents (XML or ZIP)
            if let Some(ooxml_bytes) = read_cfb_stream(&mut comp, "/OOXMLChartContents")
                && let Some((xml, is_zip)) = decode_ooxml_payload(&ooxml_bytes)
            {
                let model = parse_chart_model(&xml)?;
                let ir = model_to_ole_ir(&model, "OOXMLChartContents");
                let probe = OleChartProbe {
                    layout: if is_zip {
                        OleChartLayout::OoxmlZip
                    } else {
                        OleChartLayout::OoxmlXml
                    },
                    contents_len: ooxml_bytes.len(),
                    has_ooxml: true,
                    has_vt_chart: false,
                    has_vt_data_grid: false,
                    has_vt_chart_title: false,
                    has_chart_obj: false,
                    has_ole_pres,
                    vt_chart_version: None,
                    error_code: None,
                };
                return Ok(OleChartExtraction {
                    model,
                    ir,
                    probe,
                    ooxml_xml: Some(xml),
                });
            }

            // 2. Legacy `Contents` (`VtChart` / `VtDataGrid`)
            if let Some(contents_bytes) = read_cfb_stream(&mut comp, "/Contents") {
                let mut probe = probe_legacy_contents(&contents_bytes);
                probe.has_ole_pres = has_ole_pres;
                if probe.layout == OleChartLayout::LegacyVtChart {
                    let (model, ir) = parse_legacy_vt_chart_contents(&contents_bytes)?;
                    return Ok(OleChartExtraction {
                        model,
                        ir,
                        probe,
                        ooxml_xml: None,
                    });
                }
                return Err(Hwp2xError::InvalidFormat(
                    probe
                        .error_code
                        .unwrap_or_else(|| "UNSUPPORTED_CONTENTS_LAYOUT".to_string()),
                ));
            }

            if has_ole_pres {
                return Err(Hwp2xError::Unsupported(
                    "OLE chart contains only OlePres000 preview".to_string(),
                ));
            }
        }
    }

    // Lenient fallback: direct XML or raw legacy VtChart buffer
    if let Some((xml, is_zip)) = decode_ooxml_payload(raw_ole) {
        let model = parse_chart_model(&xml)?;
        let ir = model_to_ole_ir(&model, "OOXMLChartContents");
        let probe = OleChartProbe {
            layout: if is_zip {
                OleChartLayout::OoxmlZip
            } else {
                OleChartLayout::OoxmlXml
            },
            contents_len: raw_ole.len(),
            has_ooxml: true,
            has_vt_chart: false,
            has_vt_data_grid: false,
            has_vt_chart_title: false,
            has_chart_obj: false,
            has_ole_pres: false,
            vt_chart_version: None,
            error_code: None,
        };
        return Ok(OleChartExtraction {
            model,
            ir,
            probe,
            ooxml_xml: Some(xml),
        });
    }

    let probe = probe_legacy_contents(raw_ole);
    if probe.layout == OleChartLayout::LegacyVtChart {
        let (model, ir) = parse_legacy_vt_chart_contents(raw_ole)?;
        return Ok(OleChartExtraction {
            model,
            ir,
            probe,
            ooxml_xml: None,
        });
    }

    Err(Hwp2xError::InvalidFormat(probe.error_code.unwrap_or_else(
        || "UNSUPPORTED_CONTENTS_LAYOUT".to_string(),
    )))
}

/// Parse a legacy Hancom/VisualTools `Contents` binary stream (`VtChart 6` + `VtDataGrid`)
/// into a unified [`ChartModel`] and renderer-neutral [`OleChartIr`].
///
/// Strictly bounded against malformed/truncated binary inputs (zero panics, bounded allocations).
pub fn parse_legacy_vt_chart_contents(bytes: &[u8]) -> Result<(ChartModel, OleChartIr)> {
    let probe = probe_legacy_contents(bytes);
    if let Some(err) = probe.error_code {
        return Err(Hwp2xError::InvalidFormat(err));
    }

    // Check VtChart archive version (fail closed on unsupported future versions)
    if let Some(ver) = probe.vt_chart_version
        && !(1..=8).contains(&ver)
    {
        return Err(Hwp2xError::Unsupported(format!(
            "Unsupported VtChart archive version {ver}"
        )));
    }

    let grid = parse_vt_data_grid(bytes)?;
    let title = extract_vt_chart_title(bytes).unwrap_or_default();
    let (chart_family, grouping) = detect_vt_chart_family(bytes);
    let axis_range = extract_vt_axis_range(bytes);
    let pie_start_ang = extract_vt_pie_start_angle(bytes);

    let (categories, series, series_axis, evidence) = build_series_from_vt_grid(&grid);

    // Lower into unified ChartModel
    let mut plot = PlotSpec {
        family: chart_family,
        grouping,
        vary_colors: chart_family.is_pie_like(),
        first_slice_ang: pie_start_ang.unwrap_or(0.0),
        ..PlotSpec::default()
    };

    for (si, (ser_name, ser_vals)) in series.iter().enumerate() {
        plot.series.push(SeriesSpec {
            idx: si as u32,
            order: si as u32,
            name: ser_name.clone(),
            categories: categories.clone(),
            values: ser_vals.clone(),
            ..SeriesSpec::default()
        });
    }

    let mut axes = Vec::new();
    if !chart_family.is_pie_like() {
        let cat_ax = AxisSpec {
            id: 1,
            kind: AxisKind::Cat,
            pos: if chart_family.is_horizontal_bar() {
                AxisPos::Left
            } else {
                AxisPos::Bottom
            },
            cross_ax: 2,
            ..AxisSpec::default()
        };
        let mut val_ax = AxisSpec {
            id: 2,
            kind: AxisKind::Val,
            pos: if chart_family.is_horizontal_bar() {
                AxisPos::Bottom
            } else {
                AxisPos::Left
            },
            cross_ax: 1,
            major_gridlines: Some(ShapeStyle::default()),
            ..AxisSpec::default()
        };
        if let Some((min_v, max_v, step_v)) = axis_range {
            val_ax.min = min_v;
            val_ax.max = max_v;
            val_ax.major_unit = step_v;
        }
        plot.ax_ids = vec![1, 2];
        axes.push(cat_ax);
        axes.push(val_ax);
    }

    let model = ChartModel {
        title: if title.is_empty() {
            None
        } else {
            Some(TitleSpec {
                text: title.clone(),
                ..TitleSpec::default()
            })
        },
        auto_title_deleted: title.is_empty(),
        plots: vec![plot],
        axes,
        legend: if !series.is_empty() {
            Some(LegendSpec {
                pos: LegendPos::Right,
                overlay: false,
                ..LegendSpec::default()
            })
        } else {
            None
        },
        legend_absent: series.is_empty(),
        ..ChartModel::default()
    };

    let ir = OleChartIr {
        schema: "hwp2x.oleChartIr".to_string(),
        version: 1,
        chart_type: format!("{chart_family:?}"),
        title,
        categories,
        series: series
            .into_iter()
            .map(|(name, values)| OleChartIrSeries {
                name,
                values,
                color: None,
            })
            .collect(),
        series_axis,
        series_axis_evidence: evidence,
        source: "Contents(VtChart)".to_string(),
    };

    Ok((model, ir))
}

/// Convert any parsed [`ChartModel`] into the renderer-neutral [`OleChartIr`] JSON struct.
pub fn model_to_ole_ir(model: &ChartModel, source: &str) -> OleChartIr {
    let theme = crate::ooxml_chart::theme::ChartTheme::for_model(model);
    let categories = model.primary_categories().to_vec();
    let mut series = Vec::new();
    let mut idx = 0usize;
    for plot in &model.plots {
        for ser in &plot.series {
            let color = theme
                .resolve_shape_fill_color(&ser.sp_pr)
                .or_else(|| {
                    ser.sp_pr
                        .line
                        .as_ref()
                        .and_then(|l| theme.resolve_line_color(l))
                })
                .map(ColorRef::to_css_hex)
                .or_else(|| Some(theme.series_color(idx).to_css_hex()));
            series.push(OleChartIrSeries {
                name: ser.name.clone(),
                values: ser.values.clone(),
                color,
            });
            idx += 1;
        }
    }
    OleChartIr {
        schema: "hwp2x.oleChartIr".to_string(),
        version: 1,
        chart_type: format!("{:?}", model.primary_family()),
        title: model.effective_title().unwrap_or_default(),
        categories,
        series,
        series_axis: SeriesAxis::Columns,
        series_axis_evidence: SeriesAxisEvidence::AuthoritativeMetadata,
        source: source.to_string(),
    }
}

#[derive(Debug, Clone)]
enum VtCell {
    Empty,
    Str(String),
    Num(f64),
}

#[derive(Debug, Clone)]
struct VtGrid {
    rows: usize,
    cols: usize,
    cells: Vec<VtCell>,
    declared_cats: Option<usize>,
    declared_sers: Option<usize>,
}

/// Dimension-authoritative bounded scanner for the VisualTools `VtDataGrid` serialized archive.
fn parse_vt_data_grid(bytes: &[u8]) -> Result<VtGrid> {
    let obj_pos = find_bytes(bytes, b"VtObject\0").ok_or_else(|| {
        Hwp2xError::InvalidFormat("VtDataGrid missing VtObject header".to_string())
    })?;

    // After "VtObject\0" (9 bytes): u16 version (1), u16 dim_a, u16 dim_b
    let mut pos = obj_pos
        .checked_add(9 + 2)
        .ok_or_else(|| Hwp2xError::InvalidFormat("VtObject header overflow".to_string()))?;

    let dim_a = read_u16_le(bytes, pos)
        .ok_or_else(|| Hwp2xError::InvalidFormat("Truncated VtDataGrid dims".to_string()))?
        as usize;
    let dim_b = read_u16_le(bytes, pos + 2)
        .ok_or_else(|| Hwp2xError::InvalidFormat("Truncated VtDataGrid dims".to_string()))?
        as usize;
    pos += 4;

    if dim_a == 0 || dim_b == 0 || dim_a.saturating_mul(dim_b) > MAX_VT_GRID_CELLS {
        return Err(Hwp2xError::InvalidFormat(format!(
            "Invalid VtDataGrid dimensions: {dim_a}x{dim_b}"
        )));
    }

    let total_cells = dim_a * dim_b;
    let mut cells = Vec::with_capacity(total_cells);

    // Track registered VisualTools class IDs encountered in the collection
    let mut string_class_id: Option<u32> = None;
    let mut double_class_id: Option<u32> = None;
    let mut value_class_id: Option<u32> = None;

    let mut parsed_count = 0usize;
    let mut safety_steps = 0usize;

    while cells.len() < total_cells && pos + 4 <= bytes.len() && safety_steps < MAX_VT_OBJECTS {
        safety_steps += 1;
        let tag = read_u32_le(bytes, pos).unwrap_or(0);
        if tag == 0xFFFF_FFFF {
            // Empty / null cell sentinel
            cells.push(VtCell::Empty);
            pos += 4;
            continue;
        }

        // Non-null entry: u32 obj_id, u32 class_id
        if pos + 8 > bytes.len() {
            break;
        }
        let _obj_id = tag;
        let class_id = read_u32_le(bytes, pos + 4).unwrap_or(0);
        pos += 8;

        // Check if an inline class definition header `<u16 len><ascii\0><u16 ver>` follows
        if let Some((cls_name, next_pos)) = try_read_vt_class_header(bytes, pos) {
            pos = next_pos;
            match cls_name.as_str() {
                "VtString" => string_class_id = Some(class_id),
                "VtDouble" => double_class_id = Some(class_id),
                "VtValue" => value_class_id = Some(class_id),
                _ => {}
            }
        }

        if Some(class_id) == string_class_id {
            let Some(byte_len) = read_u16_le(bytes, pos).map(usize::from) else {
                break;
            };
            pos += 2;
            if byte_len > MAX_VT_STRING_LEN
                || pos.checked_add(byte_len).is_none_or(|e| e > bytes.len())
            {
                break;
            }
            let payload = &bytes[pos..pos + byte_len];
            let decoded = decode_vt_string(payload);
            cells.push(VtCell::Str(decoded));
            pos += byte_len;
            parsed_count += 1;
            // Skip trailing VtValue trailer (either inline `VtValue\0` definition + 4B, or 4B ref + 4B)
            pos = skip_vt_value_trailer(bytes, pos, &mut value_class_id);
        } else if Some(class_id) == double_class_id {
            let Some(val) = read_f64_le(bytes, pos) else {
                break;
            };
            pos += 8;
            // Skip 2-byte flags (often `ff ff`)
            pos = (pos + 2).min(bytes.len());
            cells.push(if val.is_finite() {
                VtCell::Num(val)
            } else {
                VtCell::Empty
            });
            parsed_count += 1;
            pos = skip_vt_value_trailer(bytes, pos, &mut value_class_id);
        } else {
            // Unknown class tag inside grid: stop scanning cleanly rather than desyncing
            break;
        }
    }

    if parsed_count == 0 {
        return Err(Hwp2xError::InvalidFormat(
            "VtDataGrid contained no readable cells".to_string(),
        ));
    }
    cells.resize(total_cells, VtCell::Empty);

    // Optional trailing explicit grid metadata: u16(1), u16(1), u16(cat_count), u16(ser_count)
    let mut declared_cats = None;
    let mut declared_sers = None;
    if pos + 8 <= bytes.len() {
        let m0 = read_u16_le(bytes, pos).unwrap_or(0);
        let m1 = read_u16_le(bytes, pos + 2).unwrap_or(0);
        let c0 = read_u16_le(bytes, pos + 4).unwrap_or(0) as usize;
        let c1 = read_u16_le(bytes, pos + 6).unwrap_or(0) as usize;
        if m0 == 1
            && m1 == 1
            && c0 > 0
            && c1 > 0
            && c0 <= dim_a.max(dim_b)
            && c1 <= dim_a.max(dim_b)
        {
            declared_cats = Some(c0);
            declared_sers = Some(c1);
        }
    }

    Ok(VtGrid {
        rows: dim_a,
        cols: dim_b,
        cells,
        declared_cats,
        declared_sers,
    })
}

fn try_read_vt_class_header(bytes: &[u8], pos: usize) -> Option<(String, usize)> {
    let len = read_u16_le(bytes, pos)? as usize;
    if !(4..=48).contains(&len) {
        return None;
    }
    let name_start = pos.checked_add(2)?;
    let name_end = name_start.checked_add(len)?;
    let ver_end = name_end.checked_add(2)?;
    if ver_end > bytes.len() {
        return None;
    }
    let slice = &bytes[name_start..name_end];
    if *slice.last()? != 0 {
        return None;
    }
    let ascii = &slice[..slice.len() - 1];
    if !ascii.starts_with(b"Vt") || !ascii.iter().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    let name = std::str::from_utf8(ascii).ok()?.to_string();
    Some((name, ver_end))
}

fn skip_vt_value_trailer(bytes: &[u8], mut pos: usize, value_class_id: &mut Option<u32>) -> usize {
    if pos + 4 > bytes.len() {
        return pos;
    }
    let cid = read_u32_le(bytes, pos).unwrap_or(0);
    // Check if an inline `VtValue\0` definition follows `cid`
    if let Some((name, after_hdr)) = try_read_vt_class_header(bytes, pos + 4)
        && name == "VtValue"
    {
        *value_class_id = Some(cid);
        // After VtValue header comes 4-byte flags/type word
        return (after_hdr + 4).min(bytes.len());
    }
    if Some(cid) == *value_class_id {
        // Class ref (4B) + flags/type word (4B)
        return (pos + 8).min(bytes.len());
    }
    // Check for standard 4B value class ref when `value_class_id` not yet seen
    if cid == 6 && pos + 8 <= bytes.len() {
        pos += 8;
    }
    pos
}

/// Decode a VisualTools `VtString` payload.
///
/// Hancom `VtString` payloads frequently store a NUL-terminated ANSI/CP949 byte string
/// immediately followed by a NUL-terminated UTF-16LE twin inside the same buffer.
/// We prefer the UTF-16LE twin when valid (guaranteeing lossless Hangul/Unicode decoding),
/// falling back cleanly to UTF-8/ASCII when absent.
fn decode_vt_string(payload: &[u8]) -> String {
    if payload.is_empty() {
        return String::new();
    }
    if let Some(nul_pos) = payload.iter().position(|&b| b == 0) {
        // Check if UTF-16LE twin follows after the first NUL (possibly 1-byte aligned pad)
        for skip in [1usize, 2usize] {
            let start = nul_pos + skip;
            if start + 2 <= payload.len() {
                let tail = &payload[start..];
                if let Some(s) = try_decode_utf16le_z(tail)
                    && !s.is_empty()
                {
                    return s;
                }
            }
        }
        // Otherwise decode the prefix before NUL
        let prefix = &payload[..nul_pos];
        if let Ok(s) = std::str::from_utf8(prefix) {
            return s.to_string();
        }
        return String::from_utf8_lossy(prefix).into_owned();
    }
    if let Some(s) = try_decode_utf16le_z(payload)
        && !s.is_empty()
    {
        return s;
    }
    String::from_utf8_lossy(payload)
        .trim_end_matches('\0')
        .to_string()
}

fn try_decode_utf16le_z(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 2 {
        return None;
    }
    let mut u16s = Vec::new();
    let mut i = 0;
    while i + 1 < bytes.len() {
        let code = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
        if code == 0 {
            break;
        }
        // Reject unlikely control chars
        if code < 0x20 && code != 0x09 && code != 0x0A {
            return None;
        }
        u16s.push(code);
        i += 2;
    }
    if u16s.is_empty() {
        return None;
    }
    let s = String::from_utf16(&u16s).ok()?;
    // Verify string contains mostly printable characters
    let printable = s
        .chars()
        .filter(|c| !c.is_control() && *c != '\u{FFFD}')
        .count();
    if printable == s.chars().count() {
        Some(s)
    } else {
        None
    }
}

#[allow(clippy::type_complexity)]
fn build_series_from_vt_grid(
    grid: &VtGrid,
) -> (
    Vec<String>,
    Vec<(String, Vec<Option<f64>>)>,
    SeriesAxis,
    SeriesAxisEvidence,
) {
    let rows = grid.rows;
    let cols = grid.cols;
    let cell =
        |r: usize, c: usize| -> &VtCell { grid.cells.get(r * cols + c).unwrap_or(&VtCell::Empty) };

    // Row 0 contains header labels across columns 1..cols; Column 0 contains labels across rows 1..rows.
    // Check whether declared_cats / declared_sers match rows-1 / cols-1 or cols-1 / rows-1.
    let mut series_in_rows = true;
    let mut evidence = SeriesAxisEvidence::DefaultConvention;

    if let (Some(dc), Some(ds)) = (grid.declared_cats, grid.declared_sers) {
        if dc + 1 == cols && ds + 1 == rows {
            series_in_rows = true;
            evidence = SeriesAxisEvidence::AuthoritativeMetadata;
        } else if dc + 1 == rows && ds + 1 == cols {
            series_in_rows = false;
            evidence = SeriesAxisEvidence::AuthoritativeMetadata;
        }
    }

    if evidence == SeriesAxisEvidence::DefaultConvention {
        // Heuristic via label naming (e.g., "계열"/"Series" in row headers vs column headers)
        let row0_has_series = (1..cols).any(|c| match cell(0, c) {
            VtCell::Str(s) => s.contains("계열") || s.to_ascii_lowercase().contains("series"),
            _ => false,
        });
        let col0_has_series = (1..rows).any(|r| match cell(r, 0) {
            VtCell::Str(s) => s.contains("계열") || s.to_ascii_lowercase().contains("series"),
            _ => false,
        });
        if row0_has_series && !col0_has_series {
            series_in_rows = false;
            evidence = SeriesAxisEvidence::EchoedLabels;
        } else if col0_has_series && !row0_has_series {
            series_in_rows = true;
            evidence = SeriesAxisEvidence::EchoedLabels;
        }
    }

    if series_in_rows {
        let mut categories = Vec::with_capacity(cols.saturating_sub(1));
        for c in 1..cols {
            let label = match cell(0, c) {
                VtCell::Str(s) => s.clone(),
                VtCell::Num(v) => crate::ooxml_chart::axis::format_general(*v),
                VtCell::Empty => format!("Category {c}"),
            };
            categories.push(label);
        }
        let mut series = Vec::with_capacity(rows.saturating_sub(1));
        for r in 1..rows {
            let name = match cell(r, 0) {
                VtCell::Str(s) if !s.is_empty() => s.clone(),
                VtCell::Num(v) => crate::ooxml_chart::axis::format_general(*v),
                _ => format!("Series {r}"),
            };
            let mut vals = Vec::with_capacity(cols.saturating_sub(1));
            for c in 1..cols {
                match cell(r, c) {
                    VtCell::Num(v) => vals.push(Some(*v)),
                    VtCell::Str(s) => {
                        vals.push(s.trim().parse::<f64>().ok().filter(|v| v.is_finite()))
                    }
                    VtCell::Empty => vals.push(None),
                }
            }
            series.push((name, vals));
        }
        (categories, series, SeriesAxis::Rows, evidence)
    } else {
        let mut categories = Vec::with_capacity(rows.saturating_sub(1));
        for r in 1..rows {
            let label = match cell(r, 0) {
                VtCell::Str(s) => s.clone(),
                VtCell::Num(v) => crate::ooxml_chart::axis::format_general(*v),
                VtCell::Empty => format!("Category {r}"),
            };
            categories.push(label);
        }
        let mut series = Vec::with_capacity(cols.saturating_sub(1));
        for c in 1..cols {
            let name = match cell(0, c) {
                VtCell::Str(s) if !s.is_empty() => s.clone(),
                VtCell::Num(v) => crate::ooxml_chart::axis::format_general(*v),
                _ => format!("Series {c}"),
            };
            let mut vals = Vec::with_capacity(rows.saturating_sub(1));
            for r in 1..rows {
                match cell(r, c) {
                    VtCell::Num(v) => vals.push(Some(*v)),
                    VtCell::Str(s) => {
                        vals.push(s.trim().parse::<f64>().ok().filter(|v| v.is_finite()))
                    }
                    VtCell::Empty => vals.push(None),
                }
            }
            series.push((name, vals));
        }
        (categories, series, SeriesAxis::Columns, evidence)
    }
}

fn extract_vt_chart_title(bytes: &[u8]) -> Option<String> {
    let pos = find_bytes(bytes, b"VtChartTitle\0")?;
    let window_end = (pos + 256).min(bytes.len());
    let slice = &bytes[pos..window_end];
    // Look for a VtString header or length-prefixed UTF-16LE title text inside the title section
    if let Some(s_pos) = find_bytes(slice, b"VtString\0") {
        let len_off = pos + s_pos + 9 + 2;
        let blen = read_u16_le(bytes, len_off)? as usize;
        if blen > 0 && blen <= MAX_VT_STRING_LEN && len_off + 2 + blen <= bytes.len() {
            let decoded = decode_vt_string(&bytes[len_off + 2..len_off + 2 + blen]);
            if !decoded.trim().is_empty() {
                return Some(decoded);
            }
        }
    }
    None
}

fn detect_vt_chart_family(bytes: &[u8]) -> (ChartFamily, ChartGrouping) {
    // VisualTools VtChartPlot carries chart type enum (0=3DBar, 1=2DBar, 2=3DLine, 3=2DLine,
    // 4=3DArea, 5=2DArea, 6=3DStep, 7=2DStep, 8=3DCombo, 9=2DCombo, 14=2DPie, 16=2DXY).
    if let Some(pos) = find_bytes(bytes, b"VtChartPlot\0")
        && let Some(code) = read_u16_le(bytes, pos + 12 + 2)
    {
        return match code {
            0 => (ChartFamily::Column3D, ChartGrouping::Clustered),
            1 => (ChartFamily::Column, ChartGrouping::Clustered),
            2 => (ChartFamily::Line3D, ChartGrouping::Clustered),
            3 => (ChartFamily::Line, ChartGrouping::Clustered),
            4 => (ChartFamily::Area3D, ChartGrouping::Clustered),
            5 => (ChartFamily::Area, ChartGrouping::Clustered),
            14 => (ChartFamily::Pie, ChartGrouping::Clustered),
            16 => (ChartFamily::Scatter, ChartGrouping::Clustered),
            _ => (ChartFamily::Column, ChartGrouping::Clustered),
        };
    }
    (ChartFamily::Column, ChartGrouping::Clustered)
}

fn extract_vt_axis_range(bytes: &[u8]) -> Option<(Option<f64>, Option<f64>, Option<f64>)> {
    let pos = find_bytes(bytes, b"VtValueBlock\0")?;
    // Bounded check for explicit auto=0 + (min, max, major_step) f64 triplet
    let off = pos.checked_add(13 + 2)?;
    if off + 26 > bytes.len() {
        return None;
    }
    let auto_flag = read_u16_le(bytes, off)?;
    if auto_flag != 0 {
        return None;
    }
    let min_v = read_f64_le(bytes, off + 2)?;
    let max_v = read_f64_le(bytes, off + 10)?;
    let step_v = read_f64_le(bytes, off + 18)?;
    if min_v.is_finite() && max_v.is_finite() && max_v > min_v {
        Some((
            Some(min_v),
            Some(max_v),
            if step_v.is_finite() && step_v > 0.0 {
                Some(step_v)
            } else {
                None
            },
        ))
    } else {
        None
    }
}

fn extract_vt_pie_start_angle(bytes: &[u8]) -> Option<f64> {
    let pos = find_bytes(bytes, b"VtPie")?;
    let off = pos.checked_add(8)?;
    let deg = read_f64_le(bytes, off)?;
    if deg.is_finite() && (-360.0..=360.0).contains(&deg) {
        Some(deg.rem_euclid(360.0))
    } else {
        None
    }
}

fn read_cfb_stream<R: Read + std::io::Seek>(
    comp: &mut cfb::CompoundFile<R>,
    path: &str,
) -> Option<Vec<u8>> {
    let mut stream = comp.open_stream(path).ok()?;
    let mut out = Vec::new();
    stream.read_to_end(&mut out).ok()?;
    Some(out)
}

fn decode_ooxml_payload(bytes: &[u8]) -> Option<(String, bool)> {
    // ZIP container (`PK\x03\x04`)
    if bytes.len() >= 4 && &bytes[..4] == b"PK\x03\x04" {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
        let archive_len = archive.len();
        for i in 0..archive_len {
            let name = archive
                .by_index_raw(i)
                .ok()?
                .name()
                .ok()?
                .to_ascii_lowercase();
            if name.ends_with(".xml") && (name.contains("chart") || archive_len == 1) {
                let (_, raw) = crate::zip_util::read_zip_index_bytes(&mut archive, i).ok()?;
                let xml = String::from_utf8(raw).ok()?;
                if xml.contains("chartSpace") {
                    return Some((xml, true));
                }
            }
        }
        return None;
    }

    // Raw UTF-8 XML
    if let Ok(xml) = std::str::from_utf8(bytes)
        && xml.contains("chartSpace")
    {
        return Some((xml.to_string(), false));
    }

    // Embedded XML inside binary header/trailer
    let start = find_bytes(bytes, b"<?xml").or_else(|| find_bytes(bytes, b"<c:chartSpace"))?;
    let end_rel = find_bytes(&bytes[start..], b"</c:chartSpace>")?;
    let end = start + end_rel + 15;
    let xml = std::str::from_utf8(&bytes[start..end]).ok()?;
    Some((xml.to_string(), false))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_f64_le(bytes: &[u8], off: usize) -> Option<f64> {
    let slice = bytes.get(off..off.checked_add(8)?)?;
    Some(f64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}
