//! Bidirectional DOCX (ECMA-376 WordprocessingML) Bridge.
//!
//! - [`parse_docx`]: Parses `[Content_Types].xml`, `docProps/core.xml`,
//!   `word/_rels/document.xml.rels`, `word/styles.xml`, `word/numbering.xml`,
//!   `word/document.xml`, `word/header*.xml`, `word/footer*.xml`, `word/footnotes.xml`,
//!   `word/endnotes.xml`, and `word/media/*` into `hwp2x`'s [`Document`] IR.
//! - [`export_docx`]: Emits a valid, deterministic fixed-epoch `.docx` ZIP package compatible
//!   with Microsoft Word, LibreOffice Writer, and Google Docs.

use crate::error::{Hwp2xError, Result};
use crate::interop::{
    InteropZipBudget, detect_image_dimensions_px, detect_image_ext, ensure_border_fill,
    ensure_char_shape, ensure_font, ensure_para_shape, mime_from_ext, normalized_bin_ext,
    push_bin_data, xml_escape,
};
use crate::model::{
    Alignment, ApplyPageTarget, BorderEdge, BorderFill, BorderLineKind, CharShape, ColumnDef,
    DocInfo, Document, DocumentFormat, DocumentSummary, DocumentVersion, EquationObject,
    FieldControl, FieldKind, FootnoteObject, HeaderFooter, HeadingKind, InlineControl,
    LineSpacingKind, PageDef, ParaShape, Paragraph, PictureObject, Run, Section, StyleDef, Table,
    TableCell, TablePageBreak, TableRow, TextWrapMode, UnderlineKind, VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;
use zip::ZipArchive;

// ─────────────────────────────────────────────────────────────────────────────
// Unit Conversions (ECMA-376 <-> HwpUnit)
// 1 pt = 20 twips (dxa) = 100 HWPUNIT  =>  1 twip = 5 HWPUNIT
// 1 inch = 914400 EMU = 7200 HWPUNIT   =>  1 HWPUNIT = 127 EMU (exact)
// ─────────────────────────────────────────────────────────────────────────────

const TWIP_TO_HWP: i32 = 5;
const HWP_TO_EMU: i64 = 127;

#[inline]
fn twips_to_hwp(twips: i32) -> HwpUnit {
    HwpUnit::new(twips.saturating_mul(TWIP_TO_HWP))
}

#[inline]
fn hwp_to_twips(u: HwpUnit) -> i32 {
    (f64::from(u.raw()) / f64::from(TWIP_TO_HWP)).round() as i32
}

#[inline]
fn emu_to_hwp(emu: i64) -> HwpUnit {
    HwpUnit::new(((emu as f64) / (HWP_TO_EMU as f64)).round() as i32)
}

#[inline]
fn hwp_to_emu(u: HwpUnit) -> i64 {
    i64::from(u.raw()).saturating_mul(HWP_TO_EMU).max(0)
}

#[inline]
fn half_pts_to_hwp(half_pts: i32) -> HwpUnit {
    // 1 half-pt = 0.5 pt = 50 HWPUNIT
    HwpUnit::new(half_pts.saturating_mul(50))
}

#[inline]
fn hwp_to_half_pts(u: HwpUnit) -> i32 {
    (u.to_pt() * 2.0).round().max(2.0) as i32
}

#[inline]
fn eighth_pts_to_hwp(eighths: i32) -> HwpUnit {
    // 1/8 pt = 12.5 HWPUNIT
    HwpUnit::new((f64::from(eighths) * 12.5).round() as i32)
}

#[inline]
fn hwp_to_eighth_pts(u: HwpUnit) -> i32 {
    (u.to_pt() * 8.0).round().clamp(1.0, 96.0) as i32
}

// ─────────────────────────────────────────────────────────────────────────────
// Helper Structures for DOCX Parsing
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct RelEntry {
    target: String,
}

#[derive(Debug, Clone, Default)]
struct DocxStyleProps {
    id: String,
    name: String,
    based_on: Option<String>,
    is_para: bool,
    para_patch: ParaPropsPatch,
    run_patch: RunPropsPatch,
}

#[derive(Debug, Clone, Default)]
struct ParaPropsPatch {
    style_id: Option<String>,
    alignment: Option<Alignment>,
    margin_left: Option<HwpUnit>,
    margin_right: Option<HwpUnit>,
    indent: Option<HwpUnit>,
    space_before: Option<HwpUnit>,
    space_after: Option<HwpUnit>,
    line_spacing: Option<(LineSpacingKind, i32)>,
    outline_lvl: Option<u8>,
    num_id: Option<u32>,
    num_ilvl: Option<u8>,
    page_break_before: Option<bool>,
    keep_with_next: Option<bool>,
    keep_lines_together: Option<bool>,
}

impl ParaPropsPatch {
    fn overlay_from(&mut self, other: &Self) {
        if other.alignment.is_some() {
            self.alignment = other.alignment;
        }
        if other.margin_left.is_some() {
            self.margin_left = other.margin_left;
        }
        if other.margin_right.is_some() {
            self.margin_right = other.margin_right;
        }
        if other.indent.is_some() {
            self.indent = other.indent;
        }
        if other.space_before.is_some() {
            self.space_before = other.space_before;
        }
        if other.space_after.is_some() {
            self.space_after = other.space_after;
        }
        if other.line_spacing.is_some() {
            self.line_spacing = other.line_spacing;
        }
        if other.outline_lvl.is_some() {
            self.outline_lvl = other.outline_lvl;
        }
        if other.num_id.is_some() {
            self.num_id = other.num_id;
        }
        if other.num_ilvl.is_some() {
            self.num_ilvl = other.num_ilvl;
        }
        if other.page_break_before.is_some() {
            self.page_break_before = other.page_break_before;
        }
        if other.keep_with_next.is_some() {
            self.keep_with_next = other.keep_with_next;
        }
        if other.keep_lines_together.is_some() {
            self.keep_lines_together = other.keep_lines_together;
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RunPropsPatch {
    style_id: Option<String>,
    font_name: Option<String>,
    base_size: Option<HwpUnit>,
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<UnderlineKind>,
    strikeout: Option<bool>,
    superscript: Option<bool>,
    subscript: Option<bool>,
    text_color: Option<ColorRef>,
    shade_color: Option<Option<ColorRef>>,
}

impl RunPropsPatch {
    fn overlay_from(&mut self, other: &Self) {
        if other.font_name.is_some() {
            self.font_name = other.font_name.clone();
        }
        if other.base_size.is_some() {
            self.base_size = other.base_size;
        }
        if other.bold.is_some() {
            self.bold = other.bold;
        }
        if other.italic.is_some() {
            self.italic = other.italic;
        }
        if other.underline.is_some() {
            self.underline = other.underline;
        }
        if other.strikeout.is_some() {
            self.strikeout = other.strikeout;
        }
        if other.superscript.is_some() {
            self.superscript = other.superscript;
        }
        if other.subscript.is_some() {
            self.subscript = other.subscript;
        }
        if other.text_color.is_some() {
            self.text_color = other.text_color;
        }
        if other.shade_color.is_some() {
            self.shade_color = other.shade_color;
        }
    }
}

#[derive(Debug, Clone, Default)]
struct NumberingMap {
    /// `abstractNumId` -> (`ilvl` -> `HeadingKind`)
    abstract_levels: BTreeMap<u32, BTreeMap<u8, HeadingKind>>,
    /// `numId` -> `abstractNumId`
    num_to_abstract: BTreeMap<u32, u32>,
}

impl NumberingMap {
    fn resolve(&self, num_id: u32, ilvl: u8) -> HeadingKind {
        if let Some(&abs_id) = self.num_to_abstract.get(&num_id)
            && let Some(levels) = self.abstract_levels.get(&abs_id)
        {
            if let Some(&k) = levels.get(&ilvl) {
                return k;
            }
            if let Some(&k) = levels.values().next() {
                return k;
            }
        }
        HeadingKind::Bullet
    }
}

struct DocxParseContext {
    doc_info: DocInfo,
    rels: BTreeMap<String, RelEntry>,
    styles: BTreeMap<String, DocxStyleProps>,
    style_id_map: BTreeMap<String, u16>,
    numbering: NumberingMap,
    media_map: BTreeMap<String, u16>,
    footnotes: BTreeMap<i32, Vec<Paragraph>>,
    endnotes: BTreeMap<i32, Vec<Paragraph>>,
    next_table_id: u32,
}

impl DocxParseContext {
    fn new() -> Self {
        Self {
            doc_info: DocInfo::default(),
            rels: BTreeMap::new(),
            styles: BTreeMap::new(),
            style_id_map: BTreeMap::new(),
            numbering: NumberingMap::default(),
            media_map: BTreeMap::new(),
            footnotes: BTreeMap::new(),
            endnotes: BTreeMap::new(),
            next_table_id: 1,
        }
    }

    fn resolve_style_chain(&self, style_id: &str) -> (ParaPropsPatch, RunPropsPatch) {
        let mut chain: Vec<&DocxStyleProps> = Vec::new();
        let mut cur = Some(style_id);
        let mut guard = 0usize;
        while let Some(id) = cur {
            if guard >= 16 {
                break;
            }
            guard += 1;
            if let Some(st) = self.styles.get(id) {
                chain.push(st);
                cur = st.based_on.as_deref();
            } else {
                break;
            }
        }
        chain.reverse();
        let mut pp = ParaPropsPatch::default();
        let mut rp = RunPropsPatch::default();
        for st in chain {
            pp.overlay_from(&st.para_patch);
            rp.overlay_from(&st.run_patch);
        }
        (pp, rp)
    }

    fn materialize_para_shape(&mut self, patch: &ParaPropsPatch) -> (u16, u16, RunPropsPatch) {
        let mut merged = ParaPropsPatch::default();
        let mut style_run = RunPropsPatch::default();
        let mut hwp_style_id = 0u16;
        let mut heading_from_style: Option<u8> = None;

        if let Some(sid) = &patch.style_id {
            let (sp, sr) = self.resolve_style_chain(sid);
            merged.overlay_from(&sp);
            style_run.overlay_from(&sr);
            if let Some(&mapped) = self.style_id_map.get(sid) {
                hwp_style_id = mapped;
            }
            heading_from_style = detect_heading_level_from_style_id(sid, self.styles.get(sid));
        }
        merged.overlay_from(patch);

        let mut ps = ParaShape::default();
        if let Some(a) = merged.alignment {
            ps.alignment = a;
        }
        if let Some(ml) = merged.margin_left {
            ps.margin_left = ml;
        }
        if let Some(mr) = merged.margin_right {
            ps.margin_right = mr;
        }
        if let Some(ind) = merged.indent {
            ps.indent = ind;
        }
        if let Some(sb) = merged.space_before {
            ps.space_before = sb;
        }
        if let Some(sa) = merged.space_after {
            ps.space_after = sa;
        }
        if let Some((kind, val)) = merged.line_spacing {
            ps.line_spacing_kind = kind;
            ps.line_spacing_value = val;
        }
        if let Some(pb) = merged.page_break_before {
            ps.page_break_before = pb;
        }
        if let Some(kwn) = merged.keep_with_next {
            ps.keep_with_next = kwn;
        }
        if let Some(klt) = merged.keep_lines_together {
            ps.keep_lines_together = klt;
        }

        if let Some(lvl) = merged.outline_lvl.or(heading_from_style) {
            ps.heading_kind = HeadingKind::Outline;
            ps.heading_level = lvl.min(5);
        } else if let Some(num_id) = merged.num_id {
            let ilvl = merged.num_ilvl.unwrap_or(0);
            ps.heading_kind = self.numbering.resolve(num_id, ilvl);
            ps.heading_level = ilvl.min(6);
        }

        let ps_id = ensure_para_shape(&mut self.doc_info, ps);
        (ps_id, hwp_style_id, style_run)
    }

    fn materialize_char_shape(&mut self, base: &RunPropsPatch, run: &RunPropsPatch) -> u16 {
        let mut merged = base.clone();
        if let Some(sid) = &run.style_id {
            let (_, sr) = self.resolve_style_chain(sid);
            merged.overlay_from(&sr);
        }
        merged.overlay_from(run);

        let mut cs = CharShape::default();
        if let Some(font) = &merged.font_name {
            let fid = ensure_font(&mut self.doc_info, font);
            cs.font_ids = [fid; 7];
        }
        if let Some(sz) = merged.base_size {
            cs.base_size = sz;
        }
        if let Some(b) = merged.bold {
            cs.bold = b;
        }
        if let Some(i) = merged.italic {
            cs.italic = i;
        }
        if let Some(u) = merged.underline {
            cs.underline = u;
        }
        if let Some(s) = merged.strikeout {
            cs.strikeout = s;
        }
        if let Some(sup) = merged.superscript {
            cs.superscript = sup;
        }
        if let Some(sub) = merged.subscript {
            cs.subscript = sub;
        }
        if let Some(col) = merged.text_color {
            cs.text_color = col;
        }
        if let Some(shd) = merged.shade_color {
            cs.shade_color = shd;
        }

        ensure_char_shape(&mut self.doc_info, cs)
    }

    fn resolve_image_by_rid(&self, rid: &str, rels: &BTreeMap<String, RelEntry>) -> Option<u16> {
        let rel = rels.get(rid)?;
        let normalized = normalize_word_target(&rel.target);
        self.media_map
            .get(&normalized)
            .copied()
            .or_else(|| self.media_map.get(&rel.target).copied())
    }
}

fn detect_heading_level_from_style_id(
    style_id: &str,
    style: Option<&DocxStyleProps>,
) -> Option<u8> {
    let candidates = [
        style_id.to_ascii_lowercase(),
        style
            .map(|s| s.name.to_ascii_lowercase())
            .unwrap_or_default(),
    ];
    for cand in candidates {
        let trimmed = cand.trim();
        if let Some(rest) = trimmed
            .strip_prefix("heading")
            .or_else(|| trimmed.strip_prefix("제목"))
        {
            let digits = rest
                .trim()
                .trim_start_matches(|c: char| !c.is_ascii_digit());
            if let Ok(n) = digits.parse::<u8>()
                && (1..=6).contains(&n)
            {
                return Some(n - 1);
            }
        }
    }
    None
}

fn normalize_word_target(target: &str) -> String {
    let clean = target.trim_start_matches('/');
    if clean.starts_with("word/") {
        clean.to_string()
    } else if let Some(rest) = clean.strip_prefix("../") {
        rest.to_string()
    } else {
        format!("word/{clean}")
    }
}

fn read_zip_text(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    budget: &mut InteropZipBudget,
    name: &str,
) -> Result<Option<String>> {
    budget.read_text(archive, name)
}

fn attr_val(e: &BytesStart<'_>, local: &[u8]) -> Option<String> {
    for a in e.attributes().flatten() {
        if a.key.local_name().as_ref().as_bytes() == local {
            return a
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned());
        }
    }
    None
}

fn parse_docx_bool(e: &BytesStart<'_>) -> bool {
    match attr_val(e, b"val") {
        None => true,
        Some(v) => !matches!(
            v.to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "none"
        ),
    }
}

fn parse_docx_color(raw: &str) -> Option<ColorRef> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("auto") || s.eq_ignore_ascii_case("none") {
        return None;
    }
    ColorRef::from_hex(s)
}

fn parse_docx_highlight(name: &str) -> Option<ColorRef> {
    match name.trim().to_ascii_lowercase().as_str() {
        "yellow" => Some(ColorRef::rgb(255, 255, 0)),
        "green" => Some(ColorRef::rgb(0, 255, 0)),
        "cyan" => Some(ColorRef::rgb(0, 255, 255)),
        "magenta" => Some(ColorRef::rgb(255, 0, 255)),
        "blue" => Some(ColorRef::rgb(0, 0, 255)),
        "red" => Some(ColorRef::rgb(255, 0, 0)),
        "darkblue" => Some(ColorRef::rgb(0, 0, 128)),
        "darkcyan" => Some(ColorRef::rgb(0, 128, 128)),
        "darkgreen" => Some(ColorRef::rgb(0, 128, 0)),
        "darkmagenta" => Some(ColorRef::rgb(128, 0, 128)),
        "darkred" => Some(ColorRef::rgb(128, 0, 0)),
        "darkyellow" => Some(ColorRef::rgb(128, 128, 0)),
        "darkgray" => Some(ColorRef::rgb(128, 128, 128)),
        "lightgray" => Some(ColorRef::rgb(192, 192, 192)),
        "black" => Some(ColorRef::BLACK),
        "white" => Some(ColorRef::WHITE),
        _ => None,
    }
}

fn parse_docx_border_edge(e: &BytesStart<'_>) -> BorderEdge {
    let val = attr_val(e, b"val").unwrap_or_default().to_ascii_lowercase();
    let kind = match val.as_str() {
        "" | "none" | "nil" => BorderLineKind::None,
        "dotted" => BorderLineKind::Dot,
        "dashed" | "dashsmallgap" => BorderLineKind::Dash,
        "dotdash" => BorderLineKind::DashDot,
        "dotdotdash" => BorderLineKind::DashDotDot,
        "double" => BorderLineKind::DoubleSlim,
        "thinthicksmallgap" | "thinthickmediumgap" | "thinthicklargegap" => {
            BorderLineKind::SlimThick
        }
        "thickthinsmallgap" | "thickthinmediumgap" | "thickthinlargegap" => {
            BorderLineKind::ThickSlim
        }
        "thinthickthinsmallgap" | "thinthickthinmediumgap" | "thinthickthinlargegap" => {
            BorderLineKind::SlimThickSlim
        }
        _ => BorderLineKind::Solid,
    };
    let width = attr_val(e, b"sz")
        .and_then(|s| s.parse::<i32>().ok())
        .map(eighth_pts_to_hwp)
        .unwrap_or_else(|| HwpUnit::from_mm(0.12));
    let color = attr_val(e, b"color")
        .as_deref()
        .and_then(parse_docx_color)
        .unwrap_or(ColorRef::BLACK);
    BorderEdge { kind, width, color }
}

fn border_kind_to_docx(kind: BorderLineKind) -> &'static str {
    match kind {
        BorderLineKind::None => "none",
        BorderLineKind::Solid => "single",
        BorderLineKind::Dash | BorderLineKind::LongDash => "dashed",
        BorderLineKind::Dot | BorderLineKind::CircleDot => "dotted",
        BorderLineKind::DashDot => "dotDash",
        BorderLineKind::DashDotDot => "dotDotDash",
        BorderLineKind::DoubleSlim => "double",
        BorderLineKind::SlimThick => "thinThickSmallGap",
        BorderLineKind::ThickSlim => "thickThinSmallGap",
        BorderLineKind::SlimThickSlim => "thinThickThinSmallGap",
    }
}

fn parse_rels_xml(xml: &str) -> BTreeMap<String, RelEntry> {
    let mut map = BTreeMap::new();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e))
                if e.local_name().as_ref().as_bytes() == b"Relationship" =>
            {
                if let (Some(id), Some(target)) = (attr_val(&e, b"Id"), attr_val(&e, b"Target")) {
                    map.insert(id, RelEntry { target });
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

fn parse_core_props(xml: &str) -> DocumentSummary {
    let mut summary = DocumentSummary::default();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut current: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.local_name().as_ref().as_bytes()).into_owned();
                current = Some(name);
            }
            Ok(Event::End(_)) => current = None,
            Ok(Event::Text(t)) => {
                if let Some(tag) = current.as_deref() {
                    let val: &str = t.as_ref();
                    match tag {
                        "title" => summary.title.push_str(val),
                        "creator" => summary.author.push_str(val),
                        "subject" => summary.subject.push_str(val),
                        "keywords" => summary.keywords.push_str(val),
                        "created" => summary.created.push_str(val),
                        "modified" => summary.modified.push_str(val),
                        _ => {}
                    }
                }
            }
            Ok(Event::GeneralRef(r)) => {
                if let (Some(tag), Some(val)) = (
                    current.as_deref(),
                    crate::zip_util::resolve_xml_general_ref(&r),
                ) {
                    match tag {
                        "title" => summary.title.push_str(&val),
                        "creator" => summary.author.push_str(&val),
                        "subject" => summary.subject.push_str(&val),
                        "keywords" => summary.keywords.push_str(&val),
                        "created" => summary.created.push_str(&val),
                        "modified" => summary.modified.push_str(&val),
                        _ => {}
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    summary
}

fn parse_numbering_xml(xml: &str) -> NumberingMap {
    let mut map = NumberingMap::default();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut cur_abs: Option<u32> = None;
    let mut cur_ilvl: Option<u8> = None;
    let mut cur_num: Option<u32> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"abstractNum" => {
                    cur_abs = attr_val(&e, b"abstractNumId").and_then(|v| v.parse().ok());
                }
                b"lvl" => {
                    cur_ilvl = attr_val(&e, b"ilvl").and_then(|v| v.parse().ok());
                }
                b"num" => {
                    cur_num = attr_val(&e, b"numId").and_then(|v| v.parse().ok());
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"numFmt" => {
                    if let (Some(abs_id), Some(ilvl)) = (cur_abs, cur_ilvl) {
                        let fmt = attr_val(&e, b"val")
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let kind = if fmt == "bullet" || fmt == "none" {
                            HeadingKind::Bullet
                        } else {
                            HeadingKind::Number
                        };
                        map.abstract_levels
                            .entry(abs_id)
                            .or_default()
                            .insert(ilvl, kind);
                    }
                }
                b"abstractNumId" => {
                    if let (Some(num_id), Some(abs_id)) = (
                        cur_num,
                        attr_val(&e, b"val").and_then(|v| v.parse::<u32>().ok()),
                    ) {
                        map.num_to_abstract.insert(num_id, abs_id);
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"abstractNum" => cur_abs = None,
                b"lvl" => cur_ilvl = None,
                b"num" => cur_num = None,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    map
}

fn parse_ppr_element(
    reader: &mut Reader<&[u8]>,
    patch: &mut ParaPropsPatch,
) -> Option<SectPrParsed> {
    let mut buf = Vec::new();
    let mut in_num_pr = false;
    let mut sect_pr: Option<SectPrParsed> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"numPr" => in_num_pr = true,
                b"sectPr" => {
                    sect_pr = Some(parse_sect_pr(reader));
                }
                _ => apply_ppr_tag(&e, patch, in_num_pr),
            },
            Ok(Event::Empty(e)) => {
                apply_ppr_tag(&e, patch, in_num_pr);
            }
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"numPr" => in_num_pr = false,
                b"pPr" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    sect_pr
}

fn apply_ppr_tag(e: &BytesStart<'_>, patch: &mut ParaPropsPatch, in_num_pr: bool) {
    match e.local_name().as_ref().as_bytes() {
        b"pStyle" => {
            patch.style_id = attr_val(e, b"val");
        }
        b"jc" => {
            if let Some(v) = attr_val(e, b"val") {
                patch.alignment = Some(match v.to_ascii_lowercase().as_str() {
                    "left" | "start" => Alignment::Left,
                    "right" | "end" => Alignment::Right,
                    "center" => Alignment::Center,
                    "both" | "justify" => Alignment::Justify,
                    "distribute" => Alignment::Distribute,
                    _ => Alignment::Left,
                });
            }
        }
        b"ind" => {
            if let Some(l) = attr_val(e, b"left")
                .or_else(|| attr_val(e, b"start"))
                .and_then(|s| s.parse::<i32>().ok())
            {
                patch.margin_left = Some(twips_to_hwp(l));
            }
            if let Some(r) = attr_val(e, b"right")
                .or_else(|| attr_val(e, b"end"))
                .and_then(|s| s.parse::<i32>().ok())
            {
                patch.margin_right = Some(twips_to_hwp(r));
            }
            if let Some(fl) = attr_val(e, b"firstLine").and_then(|s| s.parse::<i32>().ok()) {
                patch.indent = Some(twips_to_hwp(fl));
            } else if let Some(h) = attr_val(e, b"hanging").and_then(|s| s.parse::<i32>().ok()) {
                patch.indent = Some(twips_to_hwp(-h));
            }
        }
        b"spacing" => {
            if let Some(b) = attr_val(e, b"before").and_then(|s| s.parse::<i32>().ok()) {
                patch.space_before = Some(twips_to_hwp(b));
            }
            if let Some(a) = attr_val(e, b"after").and_then(|s| s.parse::<i32>().ok()) {
                patch.space_after = Some(twips_to_hwp(a));
            }
            if let Some(line) = attr_val(e, b"line").and_then(|s| s.parse::<i32>().ok()) {
                let rule = attr_val(e, b"lineRule")
                    .unwrap_or_else(|| "auto".to_string())
                    .to_ascii_lowercase();
                let ls = match rule.as_str() {
                    "exact" => (LineSpacingKind::Fixed, twips_to_hwp(line).raw()),
                    "atleast" => (LineSpacingKind::AtLeast, twips_to_hwp(line).raw()),
                    _ => {
                        // 240 = 100% single line spacing in OOXML
                        let pct = ((f64::from(line) / 240.0) * 100.0).round() as i32;
                        (LineSpacingKind::Percent, pct.max(50))
                    }
                };
                patch.line_spacing = Some(ls);
            }
        }
        b"outlineLvl" => {
            if let Some(lvl) = attr_val(e, b"val").and_then(|s| s.parse::<u8>().ok())
                && lvl < 9
            {
                patch.outline_lvl = Some(lvl);
            }
        }
        b"ilvl" if in_num_pr => {
            patch.num_ilvl = attr_val(e, b"val").and_then(|s| s.parse::<u8>().ok());
        }
        b"numId" if in_num_pr => {
            if let Some(nid) = attr_val(e, b"val").and_then(|s| s.parse::<u32>().ok())
                && nid > 0
            {
                patch.num_id = Some(nid);
            }
        }
        b"pageBreakBefore" => {
            patch.page_break_before = Some(parse_docx_bool(e));
        }
        b"keepNext" => {
            patch.keep_with_next = Some(parse_docx_bool(e));
        }
        b"keepLines" => {
            patch.keep_lines_together = Some(parse_docx_bool(e));
        }
        _ => {}
    }
}

fn parse_rpr_element(reader: &mut Reader<&[u8]>, patch: &mut RunPropsPatch) {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => apply_rpr_tag(&e, patch),
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"rPr" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn apply_rpr_tag(e: &BytesStart<'_>, patch: &mut RunPropsPatch) {
    match e.local_name().as_ref().as_bytes() {
        b"rStyle" => {
            patch.style_id = attr_val(e, b"val");
        }
        b"rFonts" => {
            if let Some(f) = attr_val(e, b"eastAsia")
                .or_else(|| attr_val(e, b"ascii"))
                .or_else(|| attr_val(e, b"hAnsi"))
            {
                patch.font_name = Some(f);
            }
        }
        b"b" | b"bCs" => {
            patch.bold = Some(parse_docx_bool(e));
        }
        b"i" | b"iCs" => {
            patch.italic = Some(parse_docx_bool(e));
        }
        b"u" => {
            let val = attr_val(e, b"val").unwrap_or_else(|| "single".to_string());
            patch.underline = Some(if val.eq_ignore_ascii_case("none") {
                UnderlineKind::None
            } else {
                UnderlineKind::Bottom
            });
        }
        b"strike" | b"dstrike" => {
            patch.strikeout = Some(parse_docx_bool(e));
        }
        b"sz" => {
            if let Some(hp) = attr_val(e, b"val").and_then(|s| s.parse::<i32>().ok()) {
                patch.base_size = Some(half_pts_to_hwp(hp));
            }
        }
        b"color" => {
            if let Some(col) = attr_val(e, b"val").as_deref().and_then(parse_docx_color) {
                patch.text_color = Some(col);
            }
        }
        b"shd" => {
            if let Some(fill) = attr_val(e, b"fill") {
                if fill.eq_ignore_ascii_case("auto") || fill.eq_ignore_ascii_case("clear") {
                    patch.shade_color = Some(None);
                } else if let Some(col) = parse_docx_color(&fill) {
                    patch.shade_color = Some(Some(col));
                }
            }
        }
        b"highlight" => {
            if let Some(val) = attr_val(e, b"val") {
                if val.eq_ignore_ascii_case("none") {
                    patch.shade_color = Some(None);
                } else if let Some(col) = parse_docx_highlight(&val) {
                    patch.shade_color = Some(Some(col));
                }
            }
        }
        b"vertAlign" => {
            if let Some(val) = attr_val(e, b"val") {
                match val.to_ascii_lowercase().as_str() {
                    "superscript" => {
                        patch.superscript = Some(true);
                        patch.subscript = Some(false);
                    }
                    "subscript" => {
                        patch.superscript = Some(false);
                        patch.subscript = Some(true);
                    }
                    _ => {
                        patch.superscript = Some(false);
                        patch.subscript = Some(false);
                    }
                }
            }
        }
        _ => {}
    }
}

fn parse_styles_xml(xml: &str, ctx: &mut DocxParseContext) {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut cur: Option<DocxStyleProps> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"style" => {
                    let st_type = attr_val(&e, b"type").unwrap_or_default();
                    let id = attr_val(&e, b"styleId").unwrap_or_default();
                    cur = Some(DocxStyleProps {
                        id,
                        name: String::new(),
                        based_on: None,
                        is_para: st_type.eq_ignore_ascii_case("paragraph"),
                        para_patch: ParaPropsPatch::default(),
                        run_patch: RunPropsPatch::default(),
                    });
                }
                b"pPr" => {
                    if let Some(st) = cur.as_mut() {
                        let _ = parse_ppr_element(&mut reader, &mut st.para_patch);
                    }
                }
                b"rPr" => {
                    if let Some(st) = cur.as_mut() {
                        parse_rpr_element(&mut reader, &mut st.run_patch);
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if let Some(st) = cur.as_mut() {
                    match e.local_name().as_ref().as_bytes() {
                        b"name" => {
                            if let Some(v) = attr_val(&e, b"val") {
                                st.name = v;
                            }
                        }
                        b"basedOn" => {
                            st.based_on = attr_val(&e, b"val");
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"style" => {
                if let Some(st) = cur.take()
                    && !st.id.is_empty()
                {
                    ctx.styles.insert(st.id.clone(), st);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    // Register paragraph styles into DocInfo.styles deterministically
    let keys: Vec<String> = ctx.styles.keys().cloned().collect();
    for key in keys {
        let is_para = ctx.styles.get(&key).map(|s| s.is_para).unwrap_or(false);
        if !is_para {
            continue;
        }
        let name = ctx
            .styles
            .get(&key)
            .map(|s| {
                if s.name.is_empty() {
                    s.id.clone()
                } else {
                    s.name.clone()
                }
            })
            .unwrap_or_else(|| key.clone());
        let (pp, rp) = ctx.resolve_style_chain(&key);
        let mut ps = ParaShape::default();
        if let Some(a) = pp.alignment {
            ps.alignment = a;
        }
        if let Some(lvl) = pp
            .outline_lvl
            .or_else(|| detect_heading_level_from_style_id(&key, ctx.styles.get(&key)))
        {
            ps.heading_kind = HeadingKind::Outline;
            ps.heading_level = lvl.min(5);
        }
        let ps_id = ensure_para_shape(&mut ctx.doc_info, ps);
        let cs_id = ctx.materialize_char_shape(&RunPropsPatch::default(), &rp);
        let next_id = ctx.doc_info.styles.len() as u16;
        ctx.doc_info.styles.push(StyleDef {
            id: next_id,
            name: name.clone(),
            english_name: key.clone(),
            para_shape_id: ps_id,
            char_shape_id: cs_id,
        });
        ctx.style_id_map.insert(key, next_id);
    }
}

#[derive(Debug, Clone, Default)]
struct SectPrParsed {
    page_def: PageDef,
    column_def: ColumnDef,
    header_refs: Vec<(ApplyPageTarget, String)>,
    footer_refs: Vec<(ApplyPageTarget, String)>,
}

fn parse_sect_pr(reader: &mut Reader<&[u8]>) -> SectPrParsed {
    let mut sp = SectPrParsed {
        page_def: PageDef::default(),
        column_def: ColumnDef::default(),
        header_refs: Vec::new(),
        footer_refs: Vec::new(),
    };
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"pgSz" => {
                    let w = attr_val(&e, b"w").and_then(|s| s.parse::<i32>().ok());
                    let h = attr_val(&e, b"h").and_then(|s| s.parse::<i32>().ok());
                    let orient = attr_val(&e, b"orient")
                        .map(|o| o.eq_ignore_ascii_case("landscape"))
                        .unwrap_or(false);
                    sp.page_def.landscape = orient;
                    if let (Some(wv), Some(hv)) = (w, h) {
                        if orient {
                            // OOXML stores swapped width/height when orient="landscape"; PageDef stores portrait dims + landscape flag
                            sp.page_def.width = twips_to_hwp(hv);
                            sp.page_def.height = twips_to_hwp(wv);
                        } else {
                            sp.page_def.width = twips_to_hwp(wv);
                            sp.page_def.height = twips_to_hwp(hv);
                        }
                    }
                }
                b"pgMar" => {
                    if let Some(v) = attr_val(&e, b"left").and_then(|s| s.parse::<i32>().ok()) {
                        sp.page_def.margins.left = twips_to_hwp(v);
                    }
                    if let Some(v) = attr_val(&e, b"right").and_then(|s| s.parse::<i32>().ok()) {
                        sp.page_def.margins.right = twips_to_hwp(v);
                    }
                    let top_tw = attr_val(&e, b"top").and_then(|s| s.parse::<i32>().ok());
                    let hdr_tw = attr_val(&e, b"header").and_then(|s| s.parse::<i32>().ok());
                    match (top_tw, hdr_tw) {
                        (Some(t), Some(h)) if t >= h => {
                            sp.page_def.margins.top = twips_to_hwp(h);
                            sp.page_def.header_margin = twips_to_hwp(t - h);
                        }
                        (Some(t), _) => {
                            sp.page_def.margins.top = twips_to_hwp(t);
                        }
                        (None, Some(h)) => {
                            sp.page_def.header_margin = twips_to_hwp(h);
                        }
                        (None, None) => {}
                    }
                    let bot_tw = attr_val(&e, b"bottom").and_then(|s| s.parse::<i32>().ok());
                    let ftr_tw = attr_val(&e, b"footer").and_then(|s| s.parse::<i32>().ok());
                    match (bot_tw, ftr_tw) {
                        (Some(b), Some(f)) if b >= f => {
                            sp.page_def.margins.bottom = twips_to_hwp(f);
                            sp.page_def.footer_margin = twips_to_hwp(b - f);
                        }
                        (Some(b), _) => {
                            sp.page_def.margins.bottom = twips_to_hwp(b);
                        }
                        (None, Some(f)) => {
                            sp.page_def.footer_margin = twips_to_hwp(f);
                        }
                        (None, None) => {}
                    }
                    if let Some(v) = attr_val(&e, b"gutter").and_then(|s| s.parse::<i32>().ok()) {
                        sp.page_def.gutter = twips_to_hwp(v);
                    }
                }
                b"cols" => {
                    if let Some(num) = attr_val(&e, b"num").and_then(|s| s.parse::<u16>().ok()) {
                        sp.column_def.count = num.max(1);
                    }
                    if let Some(gap) = attr_val(&e, b"space").and_then(|s| s.parse::<i32>().ok()) {
                        sp.column_def.gap = twips_to_hwp(gap);
                    }
                }
                b"headerReference" => {
                    if let Some(rid) = attr_val(&e, b"id") {
                        let target = parse_hf_target(attr_val(&e, b"type").as_deref());
                        sp.header_refs.push((target, rid));
                    }
                }
                b"footerReference" => {
                    if let Some(rid) = attr_val(&e, b"id") {
                        let target = parse_hf_target(attr_val(&e, b"type").as_deref());
                        sp.footer_refs.push((target, rid));
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"sectPr" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    sp
}

fn parse_hf_target(raw: Option<&str>) -> ApplyPageTarget {
    match raw.unwrap_or("default").to_ascii_lowercase().as_str() {
        "even" => ApplyPageTarget::Even,
        "first" => ApplyPageTarget::Odd,
        _ => ApplyPageTarget::Both,
    }
}

fn parse_drawing_element(
    reader: &mut Reader<&[u8]>,
    ctx: &DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
) -> Option<PictureObject> {
    let mut buf = Vec::new();
    let mut cx: Option<i64> = None;
    let mut cy: Option<i64> = None;
    let mut alt_text = String::new();
    let mut blip_rid: Option<String> = None;
    let mut treat_as_char = true;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"anchor" => treat_as_char = false,
                b"inline" => treat_as_char = true,
                b"extent" => {
                    if cx.is_none() {
                        cx = attr_val(&e, b"cx").and_then(|s| s.parse::<i64>().ok());
                        cy = attr_val(&e, b"cy").and_then(|s| s.parse::<i64>().ok());
                    }
                }
                b"docPr" => {
                    if alt_text.is_empty() {
                        alt_text = attr_val(&e, b"descr")
                            .filter(|s| !s.is_empty())
                            .or_else(|| attr_val(&e, b"name"))
                            .unwrap_or_default();
                    }
                }
                b"blip" if blip_rid.is_none() => {
                    blip_rid = attr_val(&e, b"embed").or_else(|| attr_val(&e, b"link"));
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"drawing" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let rid = blip_rid?;
    let bin_item_id = ctx.resolve_image_by_rid(&rid, rels)?;
    let (default_w, default_h) = ctx
        .doc_info
        .bin_data
        .iter()
        .find(|b| b.id == bin_item_id)
        .and_then(|b| detect_image_dimensions_px(&b.data))
        .map(|(w, h)| {
            (
                HwpUnit::from_px(f64::from(w)),
                HwpUnit::from_px(f64::from(h)),
            )
        })
        .unwrap_or((HwpUnit::from_mm(40.0), HwpUnit::from_mm(30.0)));

    Some(PictureObject {
        bin_item_id,
        width: cx
            .map(emu_to_hwp)
            .filter(|u| u.raw() > 0)
            .unwrap_or(default_w),
        height: cy
            .map(emu_to_hwp)
            .filter(|u| u.raw() > 0)
            .unwrap_or(default_h),
        treat_as_char,
        wrap_mode: TextWrapMode::TopAndBottom,
        alt_text,
    })
}

fn parse_run_element(
    reader: &mut Reader<&[u8]>,
    ctx: &mut DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
    style_run_base: &RunPropsPatch,
) -> Vec<Run> {
    let mut buf = Vec::new();
    let mut run_patch = RunPropsPatch::default();
    let mut out_runs = Vec::new();
    let mut text_acc = String::new();
    let mut in_text = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"rPr" => parse_rpr_element(reader, &mut run_patch),
                b"t" | b"delText" => in_text = true,
                b"drawing" => {
                    let cs_id = ctx.materialize_char_shape(style_run_base, &run_patch);
                    if !text_acc.is_empty() {
                        out_runs.push(Run::text(cs_id, std::mem::take(&mut text_acc)));
                    }
                    if let Some(pic) = parse_drawing_element(reader, ctx, rels) {
                        out_runs.push(Run::control(cs_id, InlineControl::Picture(pic)));
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"tab" => {
                    let cs_id = ctx.materialize_char_shape(style_run_base, &run_patch);
                    if !text_acc.is_empty() {
                        out_runs.push(Run::text(cs_id, std::mem::take(&mut text_acc)));
                    }
                    out_runs.push(Run::control(cs_id, InlineControl::Tab));
                }
                b"br" | b"cr" => {
                    let cs_id = ctx.materialize_char_shape(style_run_base, &run_patch);
                    if !text_acc.is_empty() {
                        out_runs.push(Run::text(cs_id, std::mem::take(&mut text_acc)));
                    }
                    let ctrl = match attr_val(&e, b"type").as_deref() {
                        Some("page") => InlineControl::PageBreak,
                        Some("column") => InlineControl::ColumnBreak,
                        _ => InlineControl::LineBreak,
                    };
                    out_runs.push(Run::control(cs_id, ctrl));
                }
                b"footnoteReference" => {
                    if let Some(id) = attr_val(&e, b"id").and_then(|s| s.parse::<i32>().ok())
                        && id > 0
                    {
                        let cs_id = ctx.materialize_char_shape(style_run_base, &run_patch);
                        if !text_acc.is_empty() {
                            out_runs.push(Run::text(cs_id, std::mem::take(&mut text_acc)));
                        }
                        let paras = ctx
                            .footnotes
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| vec![Paragraph::from_text("")]);
                        out_runs.push(Run::control(
                            cs_id,
                            InlineControl::Footnote(Box::new(FootnoteObject {
                                number: id as u16,
                                is_endnote: false,
                                paragraphs: paras,
                            })),
                        ));
                    }
                }
                b"endnoteReference" => {
                    if let Some(id) = attr_val(&e, b"id").and_then(|s| s.parse::<i32>().ok())
                        && id > 0
                    {
                        let cs_id = ctx.materialize_char_shape(style_run_base, &run_patch);
                        if !text_acc.is_empty() {
                            out_runs.push(Run::text(cs_id, std::mem::take(&mut text_acc)));
                        }
                        let paras = ctx
                            .endnotes
                            .get(&id)
                            .cloned()
                            .unwrap_or_else(|| vec![Paragraph::from_text("")]);
                        out_runs.push(Run::control(
                            cs_id,
                            InlineControl::Footnote(Box::new(FootnoteObject {
                                number: id as u16,
                                is_endnote: true,
                                paragraphs: paras,
                            })),
                        ));
                    }
                }
                _ => {}
            },
            Ok(Event::Text(t)) if in_text => {
                text_acc.push_str(t.as_ref());
            }
            Ok(Event::GeneralRef(r)) if in_text => {
                if let Some(decoded) = crate::zip_util::resolve_xml_general_ref(&r) {
                    text_acc.push_str(&decoded);
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"t" | b"delText" => in_text = false,
                b"r" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if !text_acc.is_empty() {
        let cs_id = ctx.materialize_char_shape(style_run_base, &run_patch);
        out_runs.push(Run::text(cs_id, text_acc));
    }
    out_runs
}

fn parse_hyperlink_element(
    start: &BytesStart<'_>,
    reader: &mut Reader<&[u8]>,
    ctx: &mut DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
    style_run_base: &RunPropsPatch,
) -> Option<Run> {
    let url = attr_val(start, b"id")
        .and_then(|rid| rels.get(&rid).map(|r| r.target.clone()))
        .or_else(|| attr_val(start, b"anchor").map(|a| format!("#{a}")))
        .unwrap_or_default();

    let mut buf = Vec::new();
    let mut display = String::new();
    let mut cs_id = 0u16;
    let mut got_cs = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) if e.local_name().as_ref().as_bytes() == b"r" => {
                let child_runs = parse_run_element(reader, ctx, rels, style_run_base);
                for r in child_runs {
                    if !got_cs {
                        cs_id = r.char_shape_id;
                        got_cs = true;
                    }
                    display.push_str(&r.text);
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"hyperlink" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if display.is_empty() && url.is_empty() {
        return None;
    }
    let text = if display.is_empty() {
        url.clone()
    } else {
        display
    };
    Some(Run::control(
        cs_id,
        InlineControl::Field(FieldControl {
            kind: FieldKind::Hyperlink,
            name: text.clone(),
            command: url,
            instruction: String::new(),
            text,
        }),
    ))
}

fn parse_omath_element(reader: &mut Reader<&[u8]>) -> String {
    let mut buf = Vec::new();
    let mut script = String::new();
    let mut depth = 1usize;
    let mut in_t = false;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref().as_bytes() == b"oMath" {
                    depth += 1;
                } else if e.local_name().as_ref().as_bytes() == b"t" {
                    in_t = true;
                }
            }
            Ok(Event::Text(t)) if in_t => {
                script.push_str(t.as_ref());
            }
            Ok(Event::GeneralRef(r)) if in_t => {
                if let Some(decoded) = crate::zip_util::resolve_xml_general_ref(&r) {
                    script.push_str(&decoded);
                }
            }
            Ok(Event::End(e)) => {
                if e.local_name().as_ref().as_bytes() == b"t" {
                    in_t = false;
                } else if e.local_name().as_ref().as_bytes() == b"oMath" {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    script
}

fn parse_paragraph_element(
    reader: &mut Reader<&[u8]>,
    ctx: &mut DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
) -> (Paragraph, Option<SectPrParsed>) {
    let mut buf = Vec::new();
    let mut ppr = ParaPropsPatch::default();
    let mut sect_pr: Option<SectPrParsed> = None;
    let mut raw_runs: Vec<Run> = Vec::new();
    let mut style_run_base = RunPropsPatch::default();
    let mut ppr_resolved = false;
    let mut para_shape_id = 0u16;
    let mut style_id = 0u16;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"pPr" => {
                    if let Some(sp) = parse_ppr_element(reader, &mut ppr) {
                        sect_pr = Some(sp);
                    }
                    let (ps_id, st_id, sr) = ctx.materialize_para_shape(&ppr);
                    para_shape_id = ps_id;
                    style_id = st_id;
                    style_run_base = sr;
                    ppr_resolved = true;
                }
                b"r" => {
                    if !ppr_resolved {
                        let (ps_id, st_id, sr) = ctx.materialize_para_shape(&ppr);
                        para_shape_id = ps_id;
                        style_id = st_id;
                        style_run_base = sr;
                        ppr_resolved = true;
                    }
                    let runs = parse_run_element(reader, ctx, rels, &style_run_base);
                    raw_runs.extend(runs);
                }
                b"hyperlink" => {
                    if !ppr_resolved {
                        let (ps_id, st_id, sr) = ctx.materialize_para_shape(&ppr);
                        para_shape_id = ps_id;
                        style_id = st_id;
                        style_run_base = sr;
                        ppr_resolved = true;
                    }
                    if let Some(run) =
                        parse_hyperlink_element(&e, reader, ctx, rels, &style_run_base)
                    {
                        raw_runs.push(run);
                    }
                }
                b"oMath" => {
                    let script = parse_omath_element(reader);
                    if !script.is_empty() {
                        raw_runs.push(Run::control(
                            0,
                            InlineControl::Equation(EquationObject::new(script)),
                        ));
                    }
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"p" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if !ppr_resolved {
        let (ps_id, st_id, _) = ctx.materialize_para_shape(&ppr);
        para_shape_id = ps_id;
        style_id = st_id;
    }

    // Coalesce adjacent text runs sharing the same char_shape_id
    let mut coalesced: Vec<Run> = Vec::with_capacity(raw_runs.len());
    for run in raw_runs {
        if run.control.is_none()
            && let Some(prev) = coalesced.last_mut()
            && prev.control.is_none()
            && prev.char_shape_id == run.char_shape_id
        {
            prev.text.push_str(&run.text);
            continue;
        }
        coalesced.push(run);
    }

    let para = Paragraph {
        para_shape_id,
        style_id,
        page_break: ppr.page_break_before.unwrap_or(false),
        runs: coalesced,
        ..Paragraph::default()
    };
    (para, sect_pr)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VMergeState {
    None,
    Restart,
    Continue,
}

#[derive(Debug, Clone)]
struct ParsedDocxCell {
    col: u16,
    col_span: u16,
    v_merge: VMergeState,
    width: HwpUnit,
    border_fill: BorderFill,
    margin: Margins,
    vertical_align: VerticalAlign,
    paragraphs: Vec<Paragraph>,
}

fn parse_tc_borders(reader: &mut Reader<&[u8]>, bf: &mut BorderFill) {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"top" => bf.top = parse_docx_border_edge(&e),
                b"bottom" => bf.bottom = parse_docx_border_edge(&e),
                b"left" | b"start" => bf.left = parse_docx_border_edge(&e),
                b"right" | b"end" => bf.right = parse_docx_border_edge(&e),
                _ => {}
            },
            Ok(Event::End(e))
                if matches!(
                    e.local_name().as_ref().as_bytes(),
                    b"tcBorders" | b"tblBorders"
                ) =>
            {
                break;
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_tc_mar(reader: &mut Reader<&[u8]>, margin: &mut Margins) {
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if let Some(w) = attr_val(&e, b"w").and_then(|s| s.parse::<i32>().ok()) {
                    let u = twips_to_hwp(w);
                    match e.local_name().as_ref().as_bytes() {
                        b"top" => margin.top = u,
                        b"bottom" => margin.bottom = u,
                        b"left" | b"start" => margin.left = u,
                        b"right" | b"end" => margin.right = u,
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"tcMar" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_table_cell_element(
    reader: &mut Reader<&[u8]>,
    ctx: &mut DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
    default_borders: &BorderFill,
    col_cursor: u16,
    grid_widths: &[HwpUnit],
) -> ParsedDocxCell {
    let mut buf = Vec::new();
    let mut col_span = 1u16;
    let mut v_merge = VMergeState::None;
    let mut width_opt: Option<HwpUnit> = None;
    let mut bf = default_borders.clone();
    let mut margin = Margins {
        left: HwpUnit::from_mm(1.8),
        right: HwpUnit::from_mm(1.8),
        top: HwpUnit::from_mm(1.0),
        bottom: HwpUnit::from_mm(1.0),
    };
    let mut vertical_align = VerticalAlign::Center;
    let mut paragraphs = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"tcPr" => {
                    let mut tc_buf = Vec::new();
                    loop {
                        match reader.read_event_into(&mut tc_buf) {
                            Ok(Event::Start(ce)) => match ce.local_name().as_ref().as_bytes() {
                                b"tcBorders" => parse_tc_borders(reader, &mut bf),
                                b"tcMar" => parse_tc_mar(reader, &mut margin),
                                _ => apply_tcpr_empty(
                                    &ce,
                                    &mut col_span,
                                    &mut v_merge,
                                    &mut width_opt,
                                    &mut bf,
                                    &mut vertical_align,
                                ),
                            },
                            Ok(Event::Empty(ce)) => {
                                apply_tcpr_empty(
                                    &ce,
                                    &mut col_span,
                                    &mut v_merge,
                                    &mut width_opt,
                                    &mut bf,
                                    &mut vertical_align,
                                );
                            }
                            Ok(Event::End(ce))
                                if ce.local_name().as_ref().as_bytes() == b"tcPr" =>
                            {
                                break;
                            }
                            Ok(Event::Eof) | Err(_) => break,
                            _ => {}
                        }
                        tc_buf.clear();
                    }
                }
                b"p" => {
                    let (p, _) = parse_paragraph_element(reader, ctx, rels);
                    paragraphs.push(p);
                }
                b"tbl" => {
                    let nested = parse_table_element(reader, ctx, rels);
                    paragraphs.push(Paragraph::with_table(nested));
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"tc" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if paragraphs.is_empty() {
        paragraphs.push(Paragraph::default());
    }

    let width = width_opt.unwrap_or_else(|| {
        let mut sum = HwpUnit::ZERO;
        for c in col_cursor..col_cursor.saturating_add(col_span) {
            if let Some(&gw) = grid_widths.get(c as usize) {
                sum = sum + gw;
            }
        }
        if sum.raw() > 0 {
            sum
        } else {
            HwpUnit::from_mm(30.0)
        }
    });

    ParsedDocxCell {
        col: col_cursor,
        col_span: col_span.max(1),
        v_merge,
        width,
        border_fill: bf,
        margin,
        vertical_align,
        paragraphs,
    }
}

fn apply_tcpr_empty(
    ce: &BytesStart<'_>,
    col_span: &mut u16,
    v_merge: &mut VMergeState,
    width_opt: &mut Option<HwpUnit>,
    bf: &mut BorderFill,
    vertical_align: &mut VerticalAlign,
) {
    match ce.local_name().as_ref().as_bytes() {
        b"gridSpan" => {
            if let Some(v) = attr_val(ce, b"val").and_then(|s| s.parse::<u16>().ok()) {
                *col_span = v.max(1);
            }
        }
        b"vMerge" => {
            let val = attr_val(ce, b"val")
                .unwrap_or_default()
                .to_ascii_lowercase();
            *v_merge = if val == "restart" {
                VMergeState::Restart
            } else {
                VMergeState::Continue
            };
        }
        b"tcW" => {
            let ty = attr_val(ce, b"type").unwrap_or_else(|| "dxa".to_string());
            if ty.eq_ignore_ascii_case("dxa")
                && let Some(w) = attr_val(ce, b"w").and_then(|s| s.parse::<i32>().ok())
                && w > 0
            {
                *width_opt = Some(twips_to_hwp(w));
            }
        }
        b"shd" => {
            if let Some(fill) = attr_val(ce, b"fill")
                && !fill.eq_ignore_ascii_case("auto")
                && !fill.eq_ignore_ascii_case("clear")
                && let Some(col) = parse_docx_color(&fill)
            {
                bf.background_color = Some(col);
            }
        }
        b"vAlign" => {
            if let Some(v) = attr_val(ce, b"val") {
                *vertical_align = match v.to_ascii_lowercase().as_str() {
                    "top" => VerticalAlign::Top,
                    "bottom" => VerticalAlign::Bottom,
                    _ => VerticalAlign::Center,
                };
            }
        }
        _ => {}
    }
}

fn parse_table_element(
    reader: &mut Reader<&[u8]>,
    ctx: &mut DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
) -> Table {
    let mut buf = Vec::new();
    let mut grid_widths: Vec<HwpUnit> = Vec::new();
    let mut default_borders = BorderFill::solid_box(1, None);
    let mut table_width_opt: Option<HwpUnit> = None;
    let mut raw_rows: Vec<(bool, HwpUnit, Vec<ParsedDocxCell>)> = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"tblPr" => {
                    let mut pbuf = Vec::new();
                    loop {
                        match reader.read_event_into(&mut pbuf) {
                            Ok(Event::Start(pe)) => match pe.local_name().as_ref().as_bytes() {
                                b"tblBorders" => parse_tc_borders(reader, &mut default_borders),
                                b"tblW" => {
                                    if attr_val(&pe, b"type")
                                        .unwrap_or_else(|| "dxa".to_string())
                                        .eq_ignore_ascii_case("dxa")
                                        && let Some(w) =
                                            attr_val(&pe, b"w").and_then(|s| s.parse::<i32>().ok())
                                        && w > 0
                                    {
                                        table_width_opt = Some(twips_to_hwp(w));
                                    }
                                }
                                _ => {}
                            },
                            Ok(Event::Empty(pe)) => {
                                if pe.local_name().as_ref().as_bytes() == b"tblW"
                                    && attr_val(&pe, b"type")
                                        .unwrap_or_else(|| "dxa".to_string())
                                        .eq_ignore_ascii_case("dxa")
                                    && let Some(w) =
                                        attr_val(&pe, b"w").and_then(|s| s.parse::<i32>().ok())
                                    && w > 0
                                {
                                    table_width_opt = Some(twips_to_hwp(w));
                                }
                            }
                            Ok(Event::End(pe))
                                if pe.local_name().as_ref().as_bytes() == b"tblPr" =>
                            {
                                break;
                            }
                            Ok(Event::Eof) | Err(_) => break,
                            _ => {}
                        }
                        pbuf.clear();
                    }
                }
                b"tblGrid" => {
                    let mut gbuf = Vec::new();
                    loop {
                        match reader.read_event_into(&mut gbuf) {
                            Ok(Event::Start(ge)) | Ok(Event::Empty(ge))
                                if ge.local_name().as_ref().as_bytes() == b"gridCol" =>
                            {
                                if let Some(w) =
                                    attr_val(&ge, b"w").and_then(|s| s.parse::<i32>().ok())
                                {
                                    grid_widths.push(twips_to_hwp(w));
                                }
                            }
                            Ok(Event::End(ge))
                                if ge.local_name().as_ref().as_bytes() == b"tblGrid" =>
                            {
                                break;
                            }
                            Ok(Event::Eof) | Err(_) => break,
                            _ => {}
                        }
                        gbuf.clear();
                    }
                }
                b"tr" => {
                    let mut tr_buf = Vec::new();
                    let mut is_header = false;
                    let mut row_height = HwpUnit::from_mm(8.0);
                    let mut cells = Vec::new();
                    let mut col_cursor = 0u16;
                    loop {
                        match reader.read_event_into(&mut tr_buf) {
                            Ok(Event::Start(te)) => match te.local_name().as_ref().as_bytes() {
                                b"trPr" => {
                                    let mut tp_buf = Vec::new();
                                    loop {
                                        match reader.read_event_into(&mut tp_buf) {
                                            Ok(Event::Start(tpe)) | Ok(Event::Empty(tpe)) => {
                                                match tpe.local_name().as_ref().as_bytes() {
                                                    b"tblHeader" => is_header = true,
                                                    b"trHeight" => {
                                                        if let Some(v) = attr_val(&tpe, b"val")
                                                            .and_then(|s| s.parse::<i32>().ok())
                                                            && v > 0
                                                        {
                                                            row_height = twips_to_hwp(v);
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            Ok(Event::End(tpe))
                                                if tpe.local_name().as_ref().as_bytes()
                                                    == b"trPr" =>
                                            {
                                                break;
                                            }
                                            Ok(Event::Eof) | Err(_) => break,
                                            _ => {}
                                        }
                                        tp_buf.clear();
                                    }
                                }
                                b"tc" => {
                                    let cell = parse_table_cell_element(
                                        reader,
                                        ctx,
                                        rels,
                                        &default_borders,
                                        col_cursor,
                                        &grid_widths,
                                    );
                                    col_cursor = col_cursor.saturating_add(cell.col_span);
                                    cells.push(cell);
                                }
                                _ => {}
                            },
                            Ok(Event::End(te)) if te.local_name().as_ref().as_bytes() == b"tr" => {
                                break;
                            }
                            Ok(Event::Eof) | Err(_) => break,
                            _ => {}
                        }
                        tr_buf.clear();
                    }
                    raw_rows.push((is_header, row_height, cells));
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"tbl" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    // Resolve vertical merges (`w:vMerge`) into `row_span` on originating cells
    let row_count = raw_rows.len() as u16;
    let max_cols_from_rows = raw_rows
        .iter()
        .map(|(_, _, cells)| {
            cells
                .iter()
                .map(|c| c.col.saturating_add(c.col_span))
                .max()
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(1);
    let col_count = (grid_widths.len() as u16).max(max_cols_from_rows).max(1);

    let mut rows: Vec<TableRow> = Vec::with_capacity(raw_rows.len());
    // Track active vertical-merge anchor `(anchor_row_idx, anchor_cell_idx)` per grid column
    let mut vmerge_anchor: BTreeMap<u16, (usize, usize)> = BTreeMap::new();
    let mut repeat_header = false;
    let mut total_height = HwpUnit::ZERO;

    for (r_idx, (is_header, row_h, parsed_cells)) in raw_rows.into_iter().enumerate() {
        if is_header {
            repeat_header = true;
        }
        total_height = total_height + row_h;
        let mut out_cells: Vec<TableCell> = Vec::new();
        for pc in parsed_cells {
            if pc.v_merge == VMergeState::Continue
                && let Some(&(ar, ac)) = vmerge_anchor.get(&pc.col)
                && let Some(anchor_cell) = rows.get_mut(ar).and_then(|r| r.cells.get_mut(ac))
            {
                anchor_cell.row_span = anchor_cell.row_span.saturating_add(1);
                anchor_cell.height = anchor_cell.height + row_h;
                continue;
            }

            let bf_id = ensure_border_fill(&mut ctx.doc_info, pc.border_fill);
            let cell_idx = out_cells.len();
            if pc.v_merge == VMergeState::Restart {
                for c in pc.col..pc.col.saturating_add(pc.col_span) {
                    vmerge_anchor.insert(c, (r_idx, cell_idx));
                }
            } else {
                for c in pc.col..pc.col.saturating_add(pc.col_span) {
                    vmerge_anchor.remove(&c);
                }
            }

            out_cells.push(TableCell {
                col: pc.col,
                row: r_idx as u16,
                col_span: pc.col_span,
                row_span: 1,
                width: pc.width,
                height: row_h,
                border_fill_id: bf_id,
                margin: pc.margin,
                vertical_align: pc.vertical_align,
                is_header,
                formula: None,
                paragraphs: pc.paragraphs,
            });
        }
        rows.push(TableRow { cells: out_cells });
    }

    let width = table_width_opt.unwrap_or_else(|| {
        let gsum = grid_widths.iter().fold(HwpUnit::ZERO, |acc, &w| acc + w);
        if gsum.raw() > 0 {
            gsum
        } else {
            HwpUnit::from_mm(150.0)
        }
    });

    let tbl_id = ctx.next_table_id;
    ctx.next_table_id = ctx.next_table_id.saturating_add(1);
    let default_bf_id = ensure_border_fill(&mut ctx.doc_info, default_borders);

    Table {
        id: tbl_id,
        row_count,
        col_count,
        width,
        height: total_height.max(HwpUnit::from_mm(8.0)),
        cell_spacing: HwpUnit::ZERO,
        page_break: TablePageBreak::Cell,
        repeat_header,
        treat_as_char: true,
        wrap_mode: TextWrapMode::TopAndBottom,
        outer_margin: Margins {
            left: HwpUnit::ZERO,
            right: HwpUnit::ZERO,
            top: HwpUnit::from_mm(1.5),
            bottom: HwpUnit::from_mm(1.5),
        },
        border_fill_id: default_bf_id,
        rows,
    }
}

fn parse_notes_xml(
    xml: &str,
    tag_name: &[u8],
    ctx: &mut DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
) -> BTreeMap<i32, Vec<Paragraph>> {
    let mut notes = BTreeMap::new();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut cur_id: Option<i32> = None;
    let mut cur_paras: Vec<Paragraph> = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if e.local_name().as_ref().as_bytes() == tag_name {
                    let ty = attr_val(&e, b"type").unwrap_or_default();
                    let id = attr_val(&e, b"id").and_then(|s| s.parse::<i32>().ok());
                    if matches!(ty.as_str(), "separator" | "continuationSeparator") {
                        cur_id = None;
                    } else {
                        cur_id = id.filter(|&v| v > 0);
                        cur_paras.clear();
                    }
                } else if cur_id.is_some() && e.local_name().as_ref().as_bytes() == b"p" {
                    let (p, _) = parse_paragraph_element(&mut reader, ctx, rels);
                    cur_paras.push(p);
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == tag_name => {
                if let Some(id) = cur_id.take() {
                    notes.insert(id, std::mem::take(&mut cur_paras));
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    notes
}

fn parse_header_footer_xml(
    xml: &str,
    ctx: &mut DocxParseContext,
    rels: &BTreeMap<String, RelEntry>,
) -> Vec<Paragraph> {
    let mut paras = Vec::new();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"p" => {
                    let (p, _) = parse_paragraph_element(&mut reader, ctx, rels);
                    paras.push(p);
                }
                b"tbl" => {
                    let t = parse_table_element(&mut reader, ctx, rels);
                    paras.push(Paragraph::with_table(t));
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
    paras
}

/// Parse an ECMA-376 `.docx` package into an `hwp2x` [`Document`].
pub fn parse_docx(bytes: &[u8]) -> Result<Document> {
    let (mut archive, mut budget) = InteropZipBudget::open_checked(bytes, "DOCX")?;

    // Validate basic DOCX structure
    let _content_types = read_zip_text(&mut archive, &mut budget, "[Content_Types].xml")?;
    let doc_xml =
        read_zip_text(&mut archive, &mut budget, "word/document.xml")?.ok_or_else(|| {
            Hwp2xError::InvalidFormat("DOCX package missing required word/document.xml".to_string())
        })?;

    let summary = read_zip_text(&mut archive, &mut budget, "docProps/core.xml")?
        .map(|xml| parse_core_props(&xml))
        .unwrap_or_default();

    let mut ctx = DocxParseContext::new();

    if let Some(rels_xml) =
        read_zip_text(&mut archive, &mut budget, "word/_rels/document.xml.rels")?
    {
        ctx.rels = parse_rels_xml(&rels_xml);
    }

    // Load all media entries in deterministic sorted order with fail-closed byte bounds
    let mut media_names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            archive
                .by_index_raw(i)
                .ok()
                .and_then(|f| f.name().ok().map(|n| n.into_owned()))
        })
        .filter(|n| n.starts_with("word/media/") && !n.ends_with('/'))
        .collect();
    media_names.sort();
    for path in media_names {
        if let Some(data) = budget.read_bytes(&mut archive, &path)? {
            let file_name = path.rsplit('/').next().unwrap_or(&path).to_string();
            let ext = file_name
                .rsplit('.')
                .next()
                .filter(|s| *s != file_name)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| detect_image_ext(&data).to_string());
            let id = push_bin_data(&mut ctx.doc_info, file_name, ext, data);
            ctx.media_map.insert(path, id);
        }
    }

    if let Some(num_xml) = read_zip_text(&mut archive, &mut budget, "word/numbering.xml")? {
        ctx.numbering = parse_numbering_xml(&num_xml);
    }
    if let Some(styles_xml) = read_zip_text(&mut archive, &mut budget, "word/styles.xml")? {
        parse_styles_xml(&styles_xml, &mut ctx);
    }

    let doc_rels = ctx.rels.clone();
    if let Some(fn_xml) = read_zip_text(&mut archive, &mut budget, "word/footnotes.xml")? {
        let fn_rels = read_zip_text(&mut archive, &mut budget, "word/_rels/footnotes.xml.rels")?
            .map(|x| parse_rels_xml(&x))
            .unwrap_or_else(|| doc_rels.clone());
        ctx.footnotes = parse_notes_xml(&fn_xml, b"footnote", &mut ctx, &fn_rels);
    }
    if let Some(en_xml) = read_zip_text(&mut archive, &mut budget, "word/endnotes.xml")? {
        let en_rels = read_zip_text(&mut archive, &mut budget, "word/_rels/endnotes.xml.rels")?
            .map(|x| parse_rels_xml(&x))
            .unwrap_or_else(|| doc_rels.clone());
        ctx.endnotes = parse_notes_xml(&en_xml, b"endnote", &mut ctx, &en_rels);
    }

    // Parse word/document.xml body into sections
    let mut sections: Vec<Section> = Vec::new();
    let mut cur_paras: Vec<Paragraph> = Vec::new();
    let mut final_sect_pr: Option<SectPrParsed> = None;

    let mut reader = Reader::from_str(&doc_xml);
    let mut buf = Vec::new();
    let mut in_body = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if !in_body {
                    if e.local_name().as_ref().as_bytes() == b"body" {
                        in_body = true;
                    }
                } else {
                    match e.local_name().as_ref().as_bytes() {
                        b"p" => {
                            let (p, sp_opt) =
                                parse_paragraph_element(&mut reader, &mut ctx, &doc_rels);
                            cur_paras.push(p);
                            if let Some(sp) = sp_opt {
                                let sec = build_section_from_sect_pr(
                                    sections.len(),
                                    std::mem::take(&mut cur_paras),
                                    &sp,
                                    &mut archive,
                                    &mut budget,
                                    &mut ctx,
                                    &doc_rels,
                                )?;
                                sections.push(sec);
                            }
                        }
                        b"tbl" => {
                            let tbl = parse_table_element(&mut reader, &mut ctx, &doc_rels);
                            cur_paras.push(Paragraph::with_table(tbl));
                        }
                        b"sectPr" => {
                            final_sect_pr = Some(parse_sect_pr(&mut reader));
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"body" => {
                in_body = false;
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Hwp2xError::Xml(e)),
            _ => {}
        }
        buf.clear();
    }

    if !cur_paras.is_empty() || sections.is_empty() {
        let sp = final_sect_pr.unwrap_or_default();
        if cur_paras.is_empty() {
            cur_paras.push(Paragraph::default());
        }
        let sec = build_section_from_sect_pr(
            sections.len(),
            cur_paras,
            &sp,
            &mut archive,
            &mut budget,
            &mut ctx,
            &doc_rels,
        )?;
        sections.push(sec);
    }

    Ok(Document {
        format: DocumentFormat::Synthetic,
        version: DocumentVersion::default(),
        summary,
        doc_info: ctx.doc_info,
        sections,
        unsupported_elements: Vec::new(),
    })
}

fn build_section_from_sect_pr(
    index: usize,
    paragraphs: Vec<Paragraph>,
    sp: &SectPrParsed,
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    budget: &mut InteropZipBudget,
    ctx: &mut DocxParseContext,
    doc_rels: &BTreeMap<String, RelEntry>,
) -> Result<Section> {
    let mut headers = Vec::new();
    for (target, rid) in &sp.header_refs {
        if let Some(rel) = doc_rels.get(rid) {
            let path = normalize_word_target(&rel.target);
            if let Some(hxml) = read_zip_text(archive, budget, &path)? {
                let hrels = read_zip_text(
                    archive,
                    budget,
                    &format!("word/_rels/{}.rels", path.rsplit('/').next().unwrap_or("")),
                )?
                .map(|x| parse_rels_xml(&x))
                .unwrap_or_else(|| doc_rels.clone());
                let hparas = parse_header_footer_xml(&hxml, ctx, &hrels);
                headers.push(HeaderFooter {
                    is_footer: false,
                    target: *target,
                    paragraphs: hparas,
                });
            }
        }
    }

    let mut footers = Vec::new();
    for (target, rid) in &sp.footer_refs {
        if let Some(rel) = doc_rels.get(rid) {
            let path = normalize_word_target(&rel.target);
            if let Some(fxml) = read_zip_text(archive, budget, &path)? {
                let frels = read_zip_text(
                    archive,
                    budget,
                    &format!("word/_rels/{}.rels", path.rsplit('/').next().unwrap_or("")),
                )?
                .map(|x| parse_rels_xml(&x))
                .unwrap_or_else(|| doc_rels.clone());
                let fparas = parse_header_footer_xml(&fxml, ctx, &frels);
                footers.push(HeaderFooter {
                    is_footer: true,
                    target: *target,
                    paragraphs: fparas,
                });
            }
        }
    }

    Ok(Section {
        index,
        page_def: sp.page_def,
        column_def: sp.column_def,
        vertical_mode: Default::default(),
        headers,
        footers,
        master_pages: Vec::new(),
        paragraphs,
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// DOCX Exporter (ECMA-376 Package Writer)
// ─────────────────────────────────────────────────────────────────────────────

struct DocxExportState<'a> {
    doc: &'a Document,
    rels: Vec<(String, String, String, bool)>, // (rId, type, target, external)
    next_rid: u32,
    media_files: BTreeMap<u16, (String, String, Vec<u8>)>, // bin_id -> (zip_path, rId, bytes)
    image_exts: BTreeSet<String>,
    footnotes: Vec<(u16, Vec<Paragraph>)>,
    next_footnote_id: u16,
    next_docpr_id: u32,
    headers: Vec<(String, String, ApplyPageTarget, String)>, // (zip_path, rId, target, xml)
    footers: Vec<(String, String, ApplyPageTarget, String)>,
}

impl<'a> DocxExportState<'a> {
    fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            rels: Vec::new(),
            next_rid: 1,
            media_files: BTreeMap::new(),
            image_exts: BTreeSet::new(),
            footnotes: Vec::new(),
            next_footnote_id: 1,
            next_docpr_id: 1,
            headers: Vec::new(),
            footers: Vec::new(),
        }
    }

    fn alloc_rel(&mut self, rel_type: &str, target: &str, external: bool) -> String {
        let rid = format!("rId{}", self.next_rid);
        self.next_rid += 1;
        self.rels.push((
            rid.clone(),
            rel_type.to_string(),
            target.to_string(),
            external,
        ));
        rid
    }

    fn ensure_image_rel(&mut self, bin_id: u16) -> Option<String> {
        if let Some((_, rid, _)) = self.media_files.get(&bin_id) {
            return Some(rid.clone());
        }
        let item = self.doc.doc_info.bin_data.iter().find(|b| b.id == bin_id)?;
        let ext = normalized_bin_ext(item);
        let rel_target = format!("media/image{bin_id}.{ext}");
        let zip_path = format!("word/{rel_target}");
        let rid = self.alloc_rel(
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image",
            &rel_target,
            false,
        );
        self.image_exts.insert(ext);
        self.media_files
            .insert(bin_id, (zip_path, rid.clone(), item.data.clone()));
        Some(rid)
    }

    fn alloc_footnote(&mut self, paras: Vec<Paragraph>) -> u16 {
        let id = self.next_footnote_id;
        self.next_footnote_id = self.next_footnote_id.saturating_add(1);
        self.footnotes.push((id, paras));
        id
    }

    fn emit_rpr(&self, cs: &CharShape) -> String {
        let mut rpr = String::from("<w:rPr>");
        let font = self.doc.doc_info.font_name(cs.font_ids[0]);
        if !font.is_empty() {
            let fesc = xml_escape(font);
            rpr.push_str(&format!(
                "<w:rFonts w:ascii=\"{fesc}\" w:hAnsi=\"{fesc}\" w:eastAsia=\"{fesc}\" w:cs=\"{fesc}\"/>"
            ));
        }
        if cs.bold {
            rpr.push_str("<w:b/><w:bCs/>");
        }
        if cs.italic {
            rpr.push_str("<w:i/><w:iCs/>");
        }
        if cs.underline != UnderlineKind::None {
            rpr.push_str("<w:u w:val=\"single\"/>");
        }
        if cs.strikeout {
            rpr.push_str("<w:strike/>");
        }
        let sz = hwp_to_half_pts(cs.base_size);
        rpr.push_str(&format!("<w:sz w:val=\"{sz}\"/><w:szCs w:val=\"{sz}\"/>"));
        if cs.text_color != ColorRef::BLACK {
            rpr.push_str(&format!(
                "<w:color w:val=\"{:02X}{:02X}{:02X}\"/>",
                cs.text_color.r, cs.text_color.g, cs.text_color.b
            ));
        }
        if let Some(bg) = cs.shade_color {
            rpr.push_str(&format!(
                "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{:02X}{:02X}{:02X}\"/>",
                bg.r, bg.g, bg.b
            ));
        }
        if cs.superscript {
            rpr.push_str("<w:vertAlign w:val=\"superscript\"/>");
        } else if cs.subscript {
            rpr.push_str("<w:vertAlign w:val=\"subscript\"/>");
        }
        rpr.push_str("</w:rPr>");
        rpr
    }

    fn emit_ppr(&self, p: &Paragraph, sect_pr_xml: Option<&str>) -> String {
        let ps = self.doc.doc_info.para_shape(p.para_shape_id);
        let mut out = String::from("<w:pPr>");

        match ps.heading_kind {
            HeadingKind::Outline => {
                let lvl = ps.heading_level.min(5);
                out.push_str(&format!("<w:pStyle w:val=\"Heading{}\"/>", lvl + 1));
                out.push_str(&format!("<w:outlineLvl w:val=\"{lvl}\"/>"));
            }
            HeadingKind::Bullet => {
                out.push_str("<w:pStyle w:val=\"ListParagraph\"/>");
                out.push_str(&format!(
                    "<w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"1\"/></w:numPr>",
                    ps.heading_level.min(8)
                ));
            }
            HeadingKind::Number => {
                out.push_str("<w:pStyle w:val=\"ListParagraph\"/>");
                out.push_str(&format!(
                    "<w:numPr><w:ilvl w:val=\"{}\"/><w:numId w:val=\"2\"/></w:numPr>",
                    ps.heading_level.min(8)
                ));
            }
            HeadingKind::None => {}
        }

        if ps.keep_with_next {
            out.push_str("<w:keepNext/>");
        }
        if ps.keep_lines_together {
            out.push_str("<w:keepLines/>");
        }
        if p.page_break || ps.page_break_before {
            out.push_str("<w:pageBreakBefore/>");
        }

        // Spacing
        let sb = hwp_to_twips(ps.space_before);
        let sa = hwp_to_twips(ps.space_after);
        let (line_attr, rule_attr) = match ps.line_spacing_kind {
            LineSpacingKind::Fixed => (
                hwp_to_twips(HwpUnit::new(ps.line_spacing_value)).max(1),
                "exact",
            ),
            LineSpacingKind::AtLeast => (
                hwp_to_twips(HwpUnit::new(ps.line_spacing_value)).max(1),
                "atLeast",
            ),
            _ => {
                let pct = if ps.line_spacing_value > 0 {
                    ps.line_spacing_value
                } else {
                    160
                };
                (((f64::from(pct) / 100.0) * 240.0).round() as i32, "auto")
            }
        };
        out.push_str(&format!(
            "<w:spacing w:before=\"{}\" w:after=\"{}\" w:line=\"{}\" w:lineRule=\"{}\"/>",
            sb.max(0),
            sa.max(0),
            line_attr.max(120),
            rule_attr
        ));

        // Indentation
        let ml = hwp_to_twips(ps.margin_left);
        let mr = hwp_to_twips(ps.margin_right);
        let ind = hwp_to_twips(ps.indent);
        if ml != 0 || mr != 0 || ind != 0 {
            out.push_str("<w:ind");
            if ml != 0 {
                out.push_str(&format!(" w:left=\"{ml}\""));
            }
            if mr != 0 {
                out.push_str(&format!(" w:right=\"{mr}\""));
            }
            if ind > 0 {
                out.push_str(&format!(" w:firstLine=\"{ind}\""));
            } else if ind < 0 {
                out.push_str(&format!(" w:hanging=\"{}\"", -ind));
            }
            out.push_str("/>");
        }

        let jc = match ps.alignment {
            Alignment::Left => "left",
            Alignment::Right => "right",
            Alignment::Center => "center",
            Alignment::Justify => "both",
            Alignment::Distribute | Alignment::DistributeSpace => "distribute",
        };
        out.push_str(&format!("<w:jc w:val=\"{jc}\"/>"));

        if let Some(sp) = sect_pr_xml {
            out.push_str(sp);
        }
        out.push_str("</w:pPr>");
        out
    }

    fn emit_paragraph(
        &mut self,
        p: &Paragraph,
        allow_footnotes: bool,
        sect_pr_xml: Option<&str>,
    ) -> String {
        // Standalone table paragraph: emit <w:tbl> directly at block level (valid OOXML!)
        if p.runs.len() == 1
            && p.runs[0].text.is_empty()
            && let Some(InlineControl::Table(tbl)) = &p.runs[0].control
            && sect_pr_xml.is_none()
        {
            return self.emit_table(tbl, allow_footnotes);
        }

        let mut out = String::new();
        let mut p_open = false;
        let ppr = self.emit_ppr(p, sect_pr_xml);

        let open_p = |out: &mut String, p_open: &mut bool, ppr: &str| {
            if !*p_open {
                out.push_str("<w:p>");
                out.push_str(ppr);
                *p_open = true;
            }
        };

        for run in &p.runs {
            let cs = self.doc.doc_info.char_shape(run.char_shape_id);
            let rpr = self.emit_rpr(&cs);

            if !run.text.is_empty() {
                open_p(&mut out, &mut p_open, &ppr);
                out.push_str(&format!(
                    "<w:r>{rpr}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
                    xml_escape(&run.text)
                ));
            }

            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Table(tbl) => {
                        if p_open {
                            out.push_str("</w:p>");
                            p_open = false;
                        }
                        out.push_str(&self.emit_table(tbl, allow_footnotes));
                    }
                    InlineControl::Picture(pic) => {
                        if let Some(rid) = self.ensure_image_rel(pic.bin_item_id) {
                            open_p(&mut out, &mut p_open, &ppr);
                            let cx = hwp_to_emu(pic.width).max(95_250);
                            let cy = hwp_to_emu(pic.height).max(95_250);
                            let docpr_id = self.next_docpr_id;
                            self.next_docpr_id += 1;
                            let alt = xml_escape(if pic.alt_text.is_empty() {
                                "image"
                            } else {
                                &pic.alt_text
                            });
                            out.push_str(&format!(
                                "<w:r><w:drawing><wp:inline distT=\"0\" distB=\"0\" distL=\"0\" distR=\"0\">\
                                 <wp:extent cx=\"{cx}\" cy=\"{cy}\"/>\
                                 <wp:docPr id=\"{docpr_id}\" name=\"Picture {docpr_id}\" descr=\"{alt}\"/>\
                                 <a:graphic xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\">\
                                 <a:graphicData uri=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
                                 <pic:pic xmlns:pic=\"http://schemas.openxmlformats.org/drawingml/2006/picture\">\
                                 <pic:nvPicPr><pic:cNvPr id=\"{docpr_id}\" name=\"image{docpr_id}\"/><pic:cNvPicPr/></pic:nvPicPr>\
                                 <pic:blipFill><a:blip r:embed=\"{rid}\"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>\
                                 <pic:spPr><a:xfrm><a:off x=\"0\" y=\"0\"/><a:ext cx=\"{cx}\" cy=\"{cy}\"/></a:xfrm>\
                                 <a:prstGeom prst=\"rect\"><a:avLst/></a:prstGeom></pic:spPr>\
                                 </pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"
                            ));
                        }
                    }
                    InlineControl::Field(f) => {
                        open_p(&mut out, &mut p_open, &ppr);
                        let display = if !f.text.is_empty() {
                            &f.text
                        } else if !f.instruction.is_empty() {
                            &f.instruction
                        } else {
                            &f.name
                        };
                        if f.kind == FieldKind::Hyperlink {
                            let url = f.command.split(';').next().unwrap_or(&f.command);
                            let rid = self.alloc_rel(
                                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink",
                                url,
                                true,
                            );
                            out.push_str(&format!(
                                "<w:hyperlink r:id=\"{rid}\" w:history=\"1\">\
                                 <w:r><w:rPr><w:rStyle w:val=\"Hyperlink\"/><w:color w:val=\"0563C1\"/><w:u w:val=\"single\"/></w:rPr>\
                                 <w:t xml:space=\"preserve\">{}</w:t></w:r></w:hyperlink>",
                                xml_escape(display)
                            ));
                        } else if !display.is_empty() {
                            out.push_str(&format!(
                                "<w:r>{rpr}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
                                xml_escape(display)
                            ));
                        }
                    }
                    InlineControl::Footnote(fn_obj) => {
                        open_p(&mut out, &mut p_open, &ppr);
                        if allow_footnotes {
                            let fn_id = self.alloc_footnote(fn_obj.paragraphs.clone());
                            out.push_str(&format!(
                                "<w:r><w:rPr><w:rStyle w:val=\"FootnoteReference\"/></w:rPr>\
                                 <w:footnoteReference w:id=\"{fn_id}\"/></w:r>"
                            ));
                        } else {
                            out.push_str(&format!(
                                "<w:r>{rpr}<w:t>[{}]</w:t></w:r>",
                                fn_obj.number
                            ));
                        }
                    }
                    InlineControl::Equation(eq) => {
                        open_p(&mut out, &mut p_open, &ppr);
                        out.push_str(&format!(
                            "<m:oMath xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\">\
                             <m:r><m:t xml:space=\"preserve\">{}</m:t></m:r></m:oMath>",
                            xml_escape(&eq.script)
                        ));
                    }
                    InlineControl::TextBox(tb) => {
                        open_p(&mut out, &mut p_open, &ppr);
                        for tp in &tb.paragraphs {
                            let pt = tp.plain_text();
                            if !pt.is_empty() {
                                out.push_str(&format!(
                                    "<w:r>{rpr}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
                                    xml_escape(&pt)
                                ));
                            }
                        }
                    }
                    InlineControl::Shape(sh) => {
                        open_p(&mut out, &mut p_open, &ppr);
                        for sp in &sh.paragraphs {
                            let pt = sp.plain_text();
                            if !pt.is_empty() {
                                out.push_str(&format!(
                                    "<w:r>{rpr}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
                                    xml_escape(&pt)
                                ));
                            }
                        }
                    }
                    InlineControl::Tab => {
                        open_p(&mut out, &mut p_open, &ppr);
                        out.push_str(&format!("<w:r>{rpr}<w:tab/></w:r>"));
                    }
                    InlineControl::LineBreak => {
                        open_p(&mut out, &mut p_open, &ppr);
                        out.push_str(&format!("<w:r>{rpr}<w:br/></w:r>"));
                    }
                    InlineControl::PageBreak => {
                        open_p(&mut out, &mut p_open, &ppr);
                        out.push_str("<w:r><w:br w:type=\"page\"/></w:r>");
                    }
                    InlineControl::ColumnBreak => {
                        open_p(&mut out, &mut p_open, &ppr);
                        out.push_str("<w:r><w:br w:type=\"column\"/></w:r>");
                    }
                    InlineControl::Chart(ch) => {
                        open_p(&mut out, &mut p_open, &ppr);
                        out.push_str(&format!(
                            "<w:r>{rpr}<w:t xml:space=\"preserve\">[Chart: {}]</w:t></w:r>",
                            xml_escape(&ch.title)
                        ));
                    }
                    InlineControl::Emf(_) => {}
                }
            }
        }

        if !p_open {
            out.push_str("<w:p>");
            out.push_str(&ppr);
            out.push_str("</w:p>");
        } else {
            out.push_str("</w:p>");
        }
        out
    }

    fn emit_table(&mut self, tbl: &Table, allow_footnotes: bool) -> String {
        let ncols = usize::from(tbl.col_count.max(1));
        let default_col_w = HwpUnit::new(tbl.width.raw().max(1000) / (ncols as i32));

        // Estimate column widths from single-column cells
        let mut col_widths = vec![default_col_w; ncols];
        for row in &tbl.rows {
            for cell in &row.cells {
                if cell.col_span <= 1 && (cell.col as usize) < ncols && cell.width.raw() > 0 {
                    col_widths[cell.col as usize] = cell.width;
                }
            }
        }

        let tbl_w_twips = hwp_to_twips(tbl.width).max(100);
        let mut out = String::new();
        out.push_str("<w:tbl><w:tblPr>");
        out.push_str(&format!("<w:tblW w:w=\"{tbl_w_twips}\" w:type=\"dxa\"/>"));
        out.push_str("<w:tblLayout w:type=\"fixed\"/>");
        out.push_str(&emit_docx_borders_tag(
            "w:tblBorders",
            &self.doc.doc_info.border_fill(tbl.border_fill_id),
        ));
        out.push_str("</w:tblPr><w:tblGrid>");
        for cw in &col_widths {
            out.push_str(&format!(
                "<w:gridCol w:w=\"{}\"/>",
                hwp_to_twips(*cw).max(100)
            ));
        }
        out.push_str("</w:tblGrid>");

        // Build occupancy map to emit valid <w:vMerge/> continuation cells in spanned rows!
        // `vspan_remaining[c]` = (remaining_rows, span_width, border_fill_id)
        #[derive(Clone)]
        struct ActiveVSpan {
            remaining: u16,
            col_span: u16,
            width: HwpUnit,
            border_fill_id: u16,
            is_origin_col: bool,
        }
        let mut active_vspans: Vec<Option<ActiveVSpan>> = vec![None; ncols];

        for row in &tbl.rows {
            let is_header = row.cells.iter().any(|c| c.is_header);
            let row_h = row
                .cells
                .iter()
                .filter(|c| c.row_span <= 1)
                .map(|c| c.height)
                .max()
                .unwrap_or_else(|| HwpUnit::from_mm(8.0));

            out.push_str("<w:tr><w:trPr>");
            if is_header {
                out.push_str("<w:tblHeader/>");
            }
            out.push_str(&format!(
                "<w:trHeight w:val=\"{}\"/>",
                hwp_to_twips(row_h).max(100)
            ));
            out.push_str("</w:trPr>");

            // Index cells in this row by starting column
            let mut by_col: BTreeMap<usize, &TableCell> = BTreeMap::new();
            for cell in &row.cells {
                by_col.insert(cell.col as usize, cell);
            }

            let mut c = 0usize;
            while c < ncols {
                if let Some(vs) = active_vspans[c].clone() {
                    if vs.is_origin_col {
                        let bf = self.doc.doc_info.border_fill(vs.border_fill_id);
                        out.push_str("<w:tc><w:tcPr>");
                        out.push_str(&format!(
                            "<w:tcW w:w=\"{}\" w:type=\"dxa\"/>",
                            hwp_to_twips(vs.width).max(100)
                        ));
                        if vs.col_span > 1 {
                            out.push_str(&format!("<w:gridSpan w:val=\"{}\"/>", vs.col_span));
                        }
                        out.push_str("<w:vMerge/>");
                        out.push_str(&emit_docx_borders_tag("w:tcBorders", &bf));
                        if let Some(bg) = bf.background_color {
                            out.push_str(&format!(
                                "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{:02X}{:02X}{:02X}\"/>",
                                bg.r, bg.g, bg.b
                            ));
                        }
                        out.push_str("</w:tcPr><w:p/></w:tc>");
                    }
                    let span = usize::from(vs.col_span.max(1));
                    for cell_slot in active_vspans.iter_mut().take((c + span).min(ncols)).skip(c) {
                        if let Some(slot) = cell_slot {
                            if slot.remaining <= 1 {
                                *cell_slot = None;
                            } else {
                                slot.remaining -= 1;
                            }
                        }
                    }
                    c += span;
                    continue;
                }

                if let Some(&cell) = by_col.get(&c) {
                    let cs = cell.col_span.max(1);
                    let rs = cell.row_span.max(1);
                    let bf = self.doc.doc_info.border_fill(cell.border_fill_id);
                    out.push_str("<w:tc><w:tcPr>");
                    out.push_str(&format!(
                        "<w:tcW w:w=\"{}\" w:type=\"dxa\"/>",
                        hwp_to_twips(cell.width).max(100)
                    ));
                    if cs > 1 {
                        out.push_str(&format!("<w:gridSpan w:val=\"{cs}\"/>"));
                    }
                    if rs > 1 {
                        out.push_str("<w:vMerge w:val=\"restart\"/>");
                        for (k, slot) in active_vspans
                            .iter_mut()
                            .enumerate()
                            .take((c + usize::from(cs)).min(ncols))
                            .skip(c)
                        {
                            *slot = Some(ActiveVSpan {
                                remaining: rs - 1,
                                col_span: cs,
                                width: cell.width,
                                border_fill_id: cell.border_fill_id,
                                is_origin_col: k == c,
                            });
                        }
                    }
                    out.push_str(&emit_docx_borders_tag("w:tcBorders", &bf));
                    if let Some(bg) = bf.background_color {
                        out.push_str(&format!(
                            "<w:shd w:val=\"clear\" w:color=\"auto\" w:fill=\"{:02X}{:02X}{:02X}\"/>",
                            bg.r, bg.g, bg.b
                        ));
                    }
                    out.push_str(&format!(
                        "<w:tcMar><w:top w:w=\"{}\" w:type=\"dxa\"/><w:left w:w=\"{}\" w:type=\"dxa\"/>\
                         <w:bottom w:w=\"{}\" w:type=\"dxa\"/><w:right w:w=\"{}\" w:type=\"dxa\"/></w:tcMar>",
                        hwp_to_twips(cell.margin.top).max(0),
                        hwp_to_twips(cell.margin.left).max(0),
                        hwp_to_twips(cell.margin.bottom).max(0),
                        hwp_to_twips(cell.margin.right).max(0),
                    ));
                    let va = match cell.vertical_align {
                        VerticalAlign::Top => "top",
                        VerticalAlign::Center => "center",
                        VerticalAlign::Bottom => "bottom",
                    };
                    out.push_str(&format!("<w:vAlign w:val=\"{va}\"/>"));
                    out.push_str("</w:tcPr>");

                    if cell.paragraphs.is_empty() {
                        out.push_str("<w:p/>");
                    } else {
                        for cp in &cell.paragraphs {
                            out.push_str(&self.emit_paragraph(cp, allow_footnotes, None));
                        }
                    }
                    out.push_str("</w:tc>");
                    c += usize::from(cs);
                } else {
                    // Sparse row filler
                    out.push_str(&format!(
                        "<w:tc><w:tcPr><w:tcW w:w=\"{}\" w:type=\"dxa\"/></w:tcPr><w:p/></w:tc>",
                        hwp_to_twips(col_widths[c]).max(100)
                    ));
                    c += 1;
                }
            }

            out.push_str("</w:tr>");
        }

        out.push_str("</w:tbl>");
        out
    }

    fn emit_sect_pr(&mut self, sec: &Section) -> String {
        let mut hdr_refs = String::new();
        for (idx, h) in sec.headers.iter().enumerate() {
            let num = self.headers.len() + 1;
            let rel_target = format!("header{num}.xml");
            let zip_path = format!("word/{rel_target}");
            let rid = self.alloc_rel(
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header",
                &rel_target,
                false,
            );
            let mut hbody = String::from(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
                 <w:hdr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
                 xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
                 xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\">",
            );
            for p in &h.paragraphs {
                hbody.push_str(&self.emit_paragraph(p, false, None));
            }
            if h.paragraphs.is_empty() {
                hbody.push_str("<w:p/>");
            }
            hbody.push_str("</w:hdr>");
            let ty = match h.target {
                ApplyPageTarget::Even => "even",
                ApplyPageTarget::Odd if idx > 0 => "first",
                _ => "default",
            };
            hdr_refs.push_str(&format!(
                "<w:headerReference w:type=\"{ty}\" r:id=\"{rid}\"/>"
            ));
            self.headers.push((zip_path, rid, h.target, hbody));
        }

        let mut ftr_refs = String::new();
        for (idx, f) in sec.footers.iter().enumerate() {
            let num = self.footers.len() + 1;
            let rel_target = format!("footer{num}.xml");
            let zip_path = format!("word/{rel_target}");
            let rid = self.alloc_rel(
                "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer",
                &rel_target,
                false,
            );
            let mut fbody = String::from(
                "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
                 <w:ftr xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
                 xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
                 xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\">",
            );
            for p in &f.paragraphs {
                fbody.push_str(&self.emit_paragraph(p, false, None));
            }
            if f.paragraphs.is_empty() {
                fbody.push_str("<w:p/>");
            }
            fbody.push_str("</w:ftr>");
            let ty = match f.target {
                ApplyPageTarget::Even => "even",
                ApplyPageTarget::Odd if idx > 0 => "first",
                _ => "default",
            };
            ftr_refs.push_str(&format!(
                "<w:footerReference w:type=\"{ty}\" r:id=\"{rid}\"/>"
            ));
            self.footers.push((zip_path, rid, f.target, fbody));
        }

        let pd = &sec.page_def;
        let pg_w = hwp_to_twips(pd.effective_width()).max(1440);
        let pg_h = hwp_to_twips(pd.effective_height()).max(1440);
        let orient = if pd.landscape {
            " w:orient=\"landscape\""
        } else {
            ""
        };
        let cols_attr = if sec.column_def.count > 1 {
            format!(
                " w:num=\"{}\" w:space=\"{}\"",
                sec.column_def.count,
                hwp_to_twips(sec.column_def.gap).max(0)
            )
        } else {
            format!(" w:space=\"{}\"", hwp_to_twips(sec.column_def.gap).max(0))
        };

        format!(
            "<w:sectPr>{hdr_refs}{ftr_refs}\
             <w:pgSz w:w=\"{pg_w}\" w:h=\"{pg_h}\"{orient}/>\
             <w:pgMar w:top=\"{}\" w:right=\"{}\" w:bottom=\"{}\" w:left=\"{}\" \
             w:header=\"{}\" w:footer=\"{}\" w:gutter=\"{}\"/>\
             <w:cols{cols_attr}/></w:sectPr>",
            hwp_to_twips(pd.margins.top + pd.header_margin).max(0),
            hwp_to_twips(pd.margins.right).max(0),
            hwp_to_twips(pd.margins.bottom + pd.footer_margin).max(0),
            hwp_to_twips(pd.margins.left).max(0),
            hwp_to_twips(pd.margins.top).max(0),
            hwp_to_twips(pd.margins.bottom).max(0),
            hwp_to_twips(pd.gutter).max(0),
        )
    }
}

fn emit_docx_borders_tag(tag: &str, bf: &BorderFill) -> String {
    let edge = |name: &str, e: &BorderEdge| -> String {
        if e.kind == BorderLineKind::None {
            format!("<w:{name} w:val=\"none\"/>")
        } else {
            format!(
                "<w:{name} w:val=\"{}\" w:sz=\"{}\" w:space=\"0\" w:color=\"{:02X}{:02X}{:02X}\"/>",
                border_kind_to_docx(e.kind),
                hwp_to_eighth_pts(e.width),
                e.color.r,
                e.color.g,
                e.color.b
            )
        }
    };
    format!(
        "<{tag}>{}{}{}{}</{tag}>",
        edge("top", &bf.top),
        edge("left", &bf.left),
        edge("bottom", &bf.bottom),
        edge("right", &bf.right),
    )
}

fn build_styles_xml(doc: &Document) -> String {
    let default_font = xml_escape(doc.doc_info.font_name(0));
    let mut s = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:docDefaults><w:rPrDefault><w:rPr>\
         <w:rFonts w:ascii=\"{default_font}\" w:hAnsi=\"{default_font}\" w:eastAsia=\"{default_font}\" w:cs=\"{default_font}\"/>\
         <w:sz w:val=\"20\"/><w:szCs w:val=\"20\"/></w:rPr></w:rPrDefault>\
         <w:pPrDefault><w:pPr><w:spacing w:before=\"0\" w:after=\"0\" w:line=\"240\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault></w:docDefaults>\
         <w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\"><w:name w:val=\"Normal\"/></w:style>\
         <w:style w:type=\"paragraph\" w:styleId=\"ListParagraph\"><w:name w:val=\"List Paragraph\"/><w:basedOn w:val=\"Normal\"/>\
         <w:pPr><w:ind w:left=\"720\"/></w:pPr></w:style>\
         <w:style w:type=\"character\" w:styleId=\"Hyperlink\"><w:name w:val=\"Hyperlink\"/>\
         <w:rPr><w:color w:val=\"0563C1\"/><w:u w:val=\"single\"/></w:rPr></w:style>\
         <w:style w:type=\"character\" w:styleId=\"FootnoteReference\"><w:name w:val=\"footnote reference\"/>\
         <w:rPr><w:vertAlign w:val=\"superscript\"/></w:rPr></w:style>\
         <w:style w:type=\"paragraph\" w:styleId=\"FootnoteText\"><w:name w:val=\"footnote text\"/><w:basedOn w:val=\"Normal\"/>\
         <w:rPr><w:sz w:val=\"18\"/><w:szCs w:val=\"18\"/></w:rPr></w:style>"
    );

    let heading_sizes = [32, 28, 24, 22, 20, 20];
    for (idx, &sz) in heading_sizes.iter().enumerate() {
        let n = idx + 1;
        s.push_str(&format!(
            "<w:style w:type=\"paragraph\" w:styleId=\"Heading{n}\"><w:name w:val=\"heading {n}\"/>\
             <w:basedOn w:val=\"Normal\"/><w:pPr><w:keepNext/><w:outlineLvl w:val=\"{idx}\"/></w:pPr>\
             <w:rPr><w:b/><w:bCs/><w:sz w:val=\"{sz}\"/><w:szCs w:val=\"{sz}\"/></w:rPr></w:style>"
        ));
    }
    s.push_str("</w:styles>\n");
    s
}

fn build_numbering_xml() -> String {
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <w:numbering xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">",
    );
    // AbstractNum 1 = Bullets
    s.push_str("<w:abstractNum w:abstractNumId=\"1\">");
    for ilvl in 0..9 {
        let indent = 720 * (ilvl + 1);
        let glyph = match ilvl % 3 {
            0 => "•",
            1 => "◦",
            _ => "▪",
        };
        s.push_str(&format!(
            "<w:lvl w:ilvl=\"{ilvl}\"><w:start w:val=\"1\"/><w:numFmt w:val=\"bullet\"/>\
             <w:lvlText w:val=\"{glyph}\"/><w:lvlJc w:val=\"left\"/>\
             <w:pPr><w:ind w:left=\"{indent}\" w:hanging=\"360\"/></w:pPr></w:lvl>"
        ));
    }
    s.push_str("</w:abstractNum>");
    // AbstractNum 2 = Decimal Numbered
    s.push_str("<w:abstractNum w:abstractNumId=\"2\">");
    for ilvl in 0..9 {
        let indent = 720 * (ilvl + 1);
        let lvl_num = ilvl + 1;
        s.push_str(&format!(
            "<w:lvl w:ilvl=\"{ilvl}\"><w:start w:val=\"1\"/><w:numFmt w:val=\"decimal\"/>\
             <w:lvlText w:val=\"%{lvl_num}.\"/><w:lvlJc w:val=\"left\"/>\
             <w:pPr><w:ind w:left=\"{indent}\" w:hanging=\"360\"/></w:pPr></w:lvl>"
        ));
    }
    s.push_str("</w:abstractNum>");
    s.push_str("<w:num w:numId=\"1\"><w:abstractNumId w:val=\"1\"/></w:num>");
    s.push_str("<w:num w:numId=\"2\"><w:abstractNumId w:val=\"2\"/></w:num>");
    s.push_str("</w:numbering>\n");
    s
}

/// Export an `hwp2x` [`Document`] to a deterministic, valid ECMA-376 `.docx` ZIP package.
pub fn export_docx(doc: &Document) -> Result<Vec<u8>> {
    let mut state = DocxExportState::new(doc);

    // Reserve standard part relationships first
    state.alloc_rel(
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles",
        "styles.xml",
        false,
    );
    state.alloc_rel(
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering",
        "numbering.xml",
        false,
    );

    let fallback_sec = Section::new(0);
    let sections: Vec<&Section> = if doc.sections.is_empty() {
        vec![&fallback_sec]
    } else {
        doc.sections.iter().collect()
    };

    let mut body_xml = String::new();
    let last_sec_idx = sections.len().saturating_sub(1);

    for (sec_idx, sec) in sections.iter().enumerate() {
        let is_last = sec_idx == last_sec_idx;
        let sect_pr_xml = state.emit_sect_pr(sec);

        if is_last {
            for p in &sec.paragraphs {
                body_xml.push_str(&state.emit_paragraph(p, true, None));
            }
            if sec.paragraphs.is_empty() {
                body_xml.push_str("<w:p/>");
            }
            body_xml.push_str(&sect_pr_xml);
        } else {
            let last_p_idx = sec.paragraphs.len().saturating_sub(1);
            if sec.paragraphs.is_empty() {
                body_xml.push_str(&format!("<w:p><w:pPr>{sect_pr_xml}</w:pPr></w:p>"));
            } else {
                for (pi, p) in sec.paragraphs.iter().enumerate() {
                    let sp = if pi == last_p_idx {
                        Some(sect_pr_xml.as_str())
                    } else {
                        None
                    };
                    body_xml.push_str(&state.emit_paragraph(p, true, sp));
                }
            }
        }
    }

    let document_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
         xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" \
         xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\">\
         <w:body>{body_xml}</w:body></w:document>\n"
    );

    let has_footnotes = !state.footnotes.is_empty();
    let footnotes_xml = if has_footnotes {
        state.alloc_rel(
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes",
            "footnotes.xml",
            false,
        );
        let mut fxml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
             <w:footnotes xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
             xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
             <w:footnote w:type=\"separator\" w:id=\"-1\"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>\
             <w:footnote w:type=\"continuationSeparator\" w:id=\"0\"><w:p><w:r><w:continuationSeparator/></w:r></w:p></w:footnote>",
        );
        let collected = std::mem::take(&mut state.footnotes);
        for (fid, paras) in collected {
            fxml.push_str(&format!("<w:footnote w:id=\"{fid}\">"));
            if paras.is_empty() {
                fxml.push_str("<w:p><w:pPr><w:pStyle w:val=\"FootnoteText\"/></w:pPr></w:p>");
            } else {
                for p in &paras {
                    fxml.push_str(&state.emit_paragraph(p, false, None));
                }
            }
            fxml.push_str("</w:footnote>");
        }
        fxml.push_str("</w:footnotes>\n");
        Some(fxml)
    } else {
        None
    };

    // Build [Content_Types].xml
    let mut ct = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">\
         <Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>\
         <Default Extension=\"xml\" ContentType=\"application/xml\"/>",
    );
    for ext in &state.image_exts {
        ct.push_str(&format!(
            "<Default Extension=\"{}\" ContentType=\"{}\"/>",
            xml_escape(ext),
            mime_from_ext(ext)
        ));
    }
    ct.push_str(
        "<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>\
         <Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>\
         <Override PartName=\"/word/numbering.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml\"/>\
         <Override PartName=\"/docProps/core.xml\" ContentType=\"application/vnd.openxmlformats-package.core-properties+xml\"/>\
         <Override PartName=\"/docProps/app.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.extended-properties+xml\"/>",
    );
    if has_footnotes {
        ct.push_str(
            "<Override PartName=\"/word/footnotes.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml\"/>",
        );
    }
    for (zip_path, _, _, _) in &state.headers {
        ct.push_str(&format!(
            "<Override PartName=\"/{zip_path}\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml\"/>"
        ));
    }
    for (zip_path, _, _, _) in &state.footers {
        ct.push_str(&format!(
            "<Override PartName=\"/{zip_path}\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml\"/>"
        ));
    }
    ct.push_str("</Types>\n");

    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
        <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
        <Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>\
        <Relationship Id=\"rId2\" Type=\"http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties\" Target=\"docProps/core.xml\"/>\
        <Relationship Id=\"rId3\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties\" Target=\"docProps/app.xml\"/>\
        </Relationships>\n";

    let mut doc_rels_xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    );
    for (rid, rtype, target, external) in &state.rels {
        if *external {
            doc_rels_xml.push_str(&format!(
                "<Relationship Id=\"{rid}\" Type=\"{rtype}\" Target=\"{}\" TargetMode=\"External\"/>",
                xml_escape(target)
            ));
        } else {
            doc_rels_xml.push_str(&format!(
                "<Relationship Id=\"{rid}\" Type=\"{rtype}\" Target=\"{}\"/>",
                xml_escape(target)
            ));
        }
    }
    doc_rels_xml.push_str("</Relationships>\n");

    let created = if doc.summary.created.is_empty() {
        "2026-01-01T00:00:00Z"
    } else {
        &doc.summary.created
    };
    let modified = if doc.summary.modified.is_empty() {
        "2026-01-01T00:00:00Z"
    } else {
        &doc.summary.modified
    };
    let core_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
         <cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" \
         xmlns:dcterms=\"http://purl.org/dc/terms/\" \
         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\">\
         <dc:title>{}</dc:title><dc:subject>{}</dc:subject><dc:creator>{}</dc:creator>\
         <cp:keywords>{}</cp:keywords>\
         <dcterms:created xsi:type=\"dcterms:W3CDTF\">{}</dcterms:created>\
         <dcterms:modified xsi:type=\"dcterms:W3CDTF\">{}</dcterms:modified>\
         </cp:coreProperties>\n",
        xml_escape(&doc.summary.title),
        xml_escape(&doc.summary.subject),
        xml_escape(&doc.summary.author),
        xml_escape(&doc.summary.keywords),
        xml_escape(created),
        xml_escape(modified),
    );

    let app_xml = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n\
        <Properties xmlns=\"http://schemas.openxmlformats.org/officeDocument/2006/extended-properties\">\
        <Application>hwp2x</Application><AppVersion>0.3.0</AppVersion></Properties>\n";

    let styles_xml = build_styles_xml(doc);
    let numbering_xml = build_numbering_xml();

    let mut zip = crate::zip_util::DeterministicZipWriter::new();

    zip.write_deflated("[Content_Types].xml", ct.as_bytes())?;

    zip.write_deflated("_rels/.rels", root_rels.as_bytes())?;

    zip.write_deflated("docProps/core.xml", core_xml.as_bytes())?;

    zip.write_deflated("docProps/app.xml", app_xml.as_bytes())?;

    zip.write_deflated("word/_rels/document.xml.rels", doc_rels_xml.as_bytes())?;

    zip.write_deflated("word/styles.xml", styles_xml.as_bytes())?;

    zip.write_deflated("word/numbering.xml", numbering_xml.as_bytes())?;

    zip.write_deflated("word/document.xml", document_xml.as_bytes())?;

    if let Some(fxml) = footnotes_xml {
        zip.write_deflated("word/footnotes.xml", fxml.as_bytes())?;
    }

    for (zip_path, _, _, xml) in &state.headers {
        zip.write_deflated(zip_path, xml.as_bytes())?;
    }
    for (zip_path, _, _, xml) in &state.footers {
        zip.write_deflated(zip_path, xml.as_bytes())?;
    }

    for (zip_path, _, data) in state.media_files.values() {
        zip.write_deflated(zip_path, data)?;
    }

    zip.finish()
}
