//! Bidirectional ODT (OASIS OpenDocument Text 1.2) Bridge.
//!
//! - [`parse_odt`]: Parses ODF 1.2 `.odt` ZIP archives (`mimetype`, `meta.xml`, `styles.xml`,
//!   `content.xml`, `Pictures/*`) into `hwp2x`'s [`Document`] IR.
//! - [`export_odt`]: Emits a valid, deterministic fixed-epoch ODF 1.2 `.odt` ZIP archive
//!   with `mimetype` stored first uncompressed, full `META-INF/manifest.xml`, `meta.xml`,
//!   `styles.xml`, `content.xml`, and `Pictures/*`.

use crate::error::{Hwp2xError, Result};
use crate::interop::{
    InteropZipBudget, detect_image_dimensions_px, detect_image_ext, ensure_border_fill,
    ensure_char_shape, ensure_font, ensure_para_shape, mime_from_ext, normalized_bin_ext,
    parse_length_to_hwp, push_bin_data, xml_escape,
};
use crate::model::{
    Alignment, ApplyPageTarget, BorderEdge, BorderFill, BorderLineKind, CharShape, ColumnDef,
    DocInfo, Document, DocumentFormat, DocumentSummary, DocumentVersion, FieldControl, FieldKind,
    FootnoteObject, HeaderFooter, HeadingKind, InlineControl, LineSpacingKind, PageDef, ParaShape,
    Paragraph, PictureObject, Run, Section, Table, TableCell, TablePageBreak, TableRow,
    TextWrapMode, UnderlineKind, VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use crate::zip_util::DeterministicZipWriter;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Write};
use zip::ZipArchive;

const ODT_MIMETYPE: &str = "application/vnd.oasis.opendocument.text";

// ─────────────────────────────────────────────────────────────────────────────
// ODT Parser
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
struct OdtStyleDef {
    parent: Option<String>,
    para: OdtParaProps,
    text: OdtTextProps,
    cell: OdtCellProps,
    col_width: Option<HwpUnit>,
    table_width: Option<HwpUnit>,
}

#[derive(Debug, Clone, Default)]
struct OdtParaProps {
    alignment: Option<Alignment>,
    margin_left: Option<HwpUnit>,
    margin_right: Option<HwpUnit>,
    indent: Option<HwpUnit>,
    space_before: Option<HwpUnit>,
    space_after: Option<HwpUnit>,
    line_spacing: Option<(LineSpacingKind, i32)>,
    page_break_before: Option<bool>,
    keep_with_next: Option<bool>,
    keep_lines_together: Option<bool>,
}

impl OdtParaProps {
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
struct OdtTextProps {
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

impl OdtTextProps {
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
struct OdtCellProps {
    border_left: Option<BorderEdge>,
    border_right: Option<BorderEdge>,
    border_top: Option<BorderEdge>,
    border_bottom: Option<BorderEdge>,
    background_color: Option<ColorRef>,
    vertical_align: Option<VerticalAlign>,
    padding: Option<Margins>,
}

struct OdtParseContext {
    doc_info: DocInfo,
    styles: BTreeMap<String, OdtStyleDef>,
    list_styles: BTreeMap<String, HeadingKind>,
    pictures: BTreeMap<String, u16>,
    page_def: PageDef,
    next_table_id: u32,
    next_footnote_num: u16,
}

impl OdtParseContext {
    fn new() -> Self {
        Self {
            doc_info: DocInfo::default(),
            styles: BTreeMap::new(),
            list_styles: BTreeMap::new(),
            pictures: BTreeMap::new(),
            page_def: PageDef::default(),
            next_table_id: 1,
            next_footnote_num: 1,
        }
    }

    fn resolve_style(&self, name: &str) -> (OdtParaProps, OdtTextProps) {
        let mut chain = Vec::new();
        let mut cur = Some(name);
        let mut guard = 0usize;
        while let Some(n) = cur {
            if guard >= 16 {
                break;
            }
            guard += 1;
            if let Some(st) = self.styles.get(n) {
                chain.push(st);
                cur = st.parent.as_deref();
            } else {
                break;
            }
        }
        chain.reverse();
        let mut pp = OdtParaProps::default();
        let mut tp = OdtTextProps::default();
        for st in chain {
            pp.overlay_from(&st.para);
            tp.overlay_from(&st.text);
        }
        (pp, tp)
    }

    fn materialize_para_shape(
        &mut self,
        style_name: Option<&str>,
        heading: Option<(HeadingKind, u8)>,
    ) -> (u16, OdtTextProps, bool) {
        let (pp, tp) = style_name
            .map(|n| self.resolve_style(n))
            .unwrap_or_default();

        let mut ps = ParaShape::default();
        if let Some(a) = pp.alignment {
            ps.alignment = a;
        }
        if let Some(v) = pp.margin_left {
            ps.margin_left = v;
        }
        if let Some(v) = pp.margin_right {
            ps.margin_right = v;
        }
        if let Some(v) = pp.indent {
            ps.indent = v;
        }
        if let Some(v) = pp.space_before {
            ps.space_before = v;
        }
        if let Some(v) = pp.space_after {
            ps.space_after = v;
        }
        if let Some((k, v)) = pp.line_spacing {
            ps.line_spacing_kind = k;
            ps.line_spacing_value = v;
        }
        if let Some(pb) = pp.page_break_before {
            ps.page_break_before = pb;
        }
        if let Some(kwn) = pp.keep_with_next {
            ps.keep_with_next = kwn;
        }
        if let Some(klt) = pp.keep_lines_together {
            ps.keep_lines_together = klt;
        }
        if let Some((hk, hl)) = heading {
            ps.heading_kind = hk;
            ps.heading_level = hl;
        }

        let pb = ps.page_break_before;
        let ps_id = ensure_para_shape(&mut self.doc_info, ps);
        (ps_id, tp, pb)
    }

    fn materialize_char_shape(&mut self, base: &OdtTextProps, span_style: Option<&str>) -> u16 {
        let mut merged = base.clone();
        if let Some(sn) = span_style {
            let (_, stp) = self.resolve_style(sn);
            merged.overlay_from(&stp);
        }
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
        if let Some(c) = merged.text_color {
            cs.text_color = c;
        }
        if let Some(bg) = merged.shade_color {
            cs.shade_color = bg;
        }
        ensure_char_shape(&mut self.doc_info, cs)
    }

    fn resolve_picture(&self, href: &str) -> Option<u16> {
        let clean = href.trim_start_matches("./").trim_start_matches('/');
        self.pictures
            .get(clean)
            .copied()
            .or_else(|| self.pictures.get(href).copied())
    }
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

fn read_zip_text(
    archive: &mut ZipArchive<Cursor<&[u8]>>,
    budget: &mut InteropZipBudget,
    name: &str,
) -> Result<Option<String>> {
    budget.read_text(archive, name)
}

fn parse_fo_border(raw: &str) -> BorderEdge {
    let s = raw.trim();
    if s.eq_ignore_ascii_case("none") || s.is_empty() {
        return BorderEdge {
            kind: BorderLineKind::None,
            width: HwpUnit::ZERO,
            color: ColorRef::BLACK,
        };
    }
    let mut width = HwpUnit::from_mm(0.18);
    let mut kind = BorderLineKind::Solid;
    let mut color = ColorRef::BLACK;
    for tok in s.split_whitespace() {
        let low = tok.to_ascii_lowercase();
        if low.starts_with('#') {
            if let Some(c) = ColorRef::from_hex(&low) {
                color = c;
            }
        } else if matches!(
            low.as_str(),
            "solid" | "dashed" | "dotted" | "double" | "none"
        ) {
            kind = match low.as_str() {
                "none" => BorderLineKind::None,
                "dashed" => BorderLineKind::Dash,
                "dotted" => BorderLineKind::Dot,
                "double" => BorderLineKind::DoubleSlim,
                _ => BorderLineKind::Solid,
            };
        } else if let Some(u) = parse_length_to_hwp(&low) {
            width = u;
        }
    }
    BorderEdge { kind, width, color }
}

fn parse_odt_styles_block(xml: &str, ctx: &mut OdtParseContext) {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut cur_style_name: Option<String> = None;
    let mut cur_list_name: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"style" => {
                    if let Some(name) = attr_val(&e, b"name") {
                        let parent = attr_val(&e, b"parent-style-name");
                        ctx.styles.entry(name.clone()).or_default().parent = parent;
                        cur_style_name = Some(name);
                    }
                }
                b"list-style" => {
                    cur_list_name = attr_val(&e, b"name");
                }
                b"list-level-style-bullet" => {
                    if let Some(ln) = &cur_list_name {
                        ctx.list_styles
                            .entry(ln.clone())
                            .or_insert(HeadingKind::Bullet);
                    }
                }
                b"list-level-style-number" => {
                    if let Some(ln) = &cur_list_name {
                        ctx.list_styles
                            .entry(ln.clone())
                            .or_insert(HeadingKind::Number);
                    }
                }
                b"paragraph-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                    {
                        apply_odt_para_props(&e, &mut st.para);
                    }
                }
                b"text-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                    {
                        apply_odt_text_props(&e, &mut st.text);
                    }
                }
                b"table-cell-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                    {
                        apply_odt_cell_props(&e, &mut st.cell);
                    }
                }
                b"table-column-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                        && let Some(w) =
                            attr_val(&e, b"column-width").and_then(|s| parse_length_to_hwp(&s))
                    {
                        st.col_width = Some(w);
                    }
                }
                b"table-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                        && let Some(w) =
                            attr_val(&e, b"width").and_then(|s| parse_length_to_hwp(&s))
                    {
                        st.table_width = Some(w);
                    }
                }
                b"page-layout-properties" => {
                    apply_odt_page_layout(&e, &mut ctx.page_def);
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"list-level-style-bullet" => {
                    if let Some(ln) = &cur_list_name {
                        ctx.list_styles
                            .entry(ln.clone())
                            .or_insert(HeadingKind::Bullet);
                    }
                }
                b"list-level-style-number" => {
                    if let Some(ln) = &cur_list_name {
                        ctx.list_styles
                            .entry(ln.clone())
                            .or_insert(HeadingKind::Number);
                    }
                }
                b"paragraph-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                    {
                        apply_odt_para_props(&e, &mut st.para);
                    }
                }
                b"text-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                    {
                        apply_odt_text_props(&e, &mut st.text);
                    }
                }
                b"table-cell-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                    {
                        apply_odt_cell_props(&e, &mut st.cell);
                    }
                }
                b"table-column-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                        && let Some(w) =
                            attr_val(&e, b"column-width").and_then(|s| parse_length_to_hwp(&s))
                    {
                        st.col_width = Some(w);
                    }
                }
                b"table-properties" => {
                    if let Some(sn) = cur_style_name.as_deref()
                        && let Some(st) = ctx.styles.get_mut(sn)
                        && let Some(w) =
                            attr_val(&e, b"width").and_then(|s| parse_length_to_hwp(&s))
                    {
                        st.table_width = Some(w);
                    }
                }
                b"page-layout-properties" => {
                    apply_odt_page_layout(&e, &mut ctx.page_def);
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"style" => cur_style_name = None,
                b"list-style" => cur_list_name = None,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn apply_odt_para_props(e: &BytesStart<'_>, pp: &mut OdtParaProps) {
    if let Some(a) = attr_val(e, b"text-align") {
        pp.alignment = Some(match a.to_ascii_lowercase().as_str() {
            "left" | "start" => Alignment::Left,
            "right" | "end" => Alignment::Right,
            "center" => Alignment::Center,
            "justify" => Alignment::Justify,
            _ => Alignment::Left,
        });
    }
    if let Some(v) = attr_val(e, b"margin-left").and_then(|s| parse_length_to_hwp(&s)) {
        pp.margin_left = Some(v);
    }
    if let Some(v) = attr_val(e, b"margin-right").and_then(|s| parse_length_to_hwp(&s)) {
        pp.margin_right = Some(v);
    }
    if let Some(v) = attr_val(e, b"text-indent").and_then(|s| parse_length_to_hwp(&s)) {
        pp.indent = Some(v);
    }
    if let Some(v) = attr_val(e, b"margin-top").and_then(|s| parse_length_to_hwp(&s)) {
        pp.space_before = Some(v);
    }
    if let Some(v) = attr_val(e, b"margin-bottom").and_then(|s| parse_length_to_hwp(&s)) {
        pp.space_after = Some(v);
    }
    if let Some(lh) = attr_val(e, b"line-height") {
        let trimmed = lh.trim();
        if let Some(pct) = trimmed.strip_suffix('%')
            && let Ok(v) = pct.trim().parse::<f64>()
        {
            pp.line_spacing = Some((LineSpacingKind::Percent, v.round() as i32));
        } else if let Some(u) = parse_length_to_hwp(trimmed) {
            pp.line_spacing = Some((LineSpacingKind::Fixed, u.raw()));
        }
    }
    if let Some(bb) = attr_val(e, b"break-before")
        && bb.eq_ignore_ascii_case("page")
    {
        pp.page_break_before = Some(true);
    }
    if let Some(kn) = attr_val(e, b"keep-with-next")
        && kn.eq_ignore_ascii_case("always")
    {
        pp.keep_with_next = Some(true);
    }
    if let Some(kt) = attr_val(e, b"keep-together")
        && kt.eq_ignore_ascii_case("always")
    {
        pp.keep_lines_together = Some(true);
    }
}

fn apply_odt_text_props(e: &BytesStart<'_>, tp: &mut OdtTextProps) {
    if let Some(f) = attr_val(e, b"font-name-asian")
        .or_else(|| attr_val(e, b"font-name"))
        .or_else(|| attr_val(e, b"font-family"))
    {
        tp.font_name = Some(f.trim_matches('\'').trim_matches('"').to_string());
    }
    if let Some(sz) = attr_val(e, b"font-size-asian")
        .or_else(|| attr_val(e, b"font-size"))
        .and_then(|s| parse_length_to_hwp(&s))
    {
        tp.base_size = Some(sz);
    }
    if let Some(fw) = attr_val(e, b"font-weight-asian").or_else(|| attr_val(e, b"font-weight")) {
        tp.bold = Some(
            fw.eq_ignore_ascii_case("bold") || fw.parse::<u32>().map(|n| n >= 600).unwrap_or(false),
        );
    }
    if let Some(fs) = attr_val(e, b"font-style-asian").or_else(|| attr_val(e, b"font-style")) {
        tp.italic = Some(fs.eq_ignore_ascii_case("italic") || fs.eq_ignore_ascii_case("oblique"));
    }
    if let Some(ul) = attr_val(e, b"text-underline-style") {
        tp.underline = Some(if ul.eq_ignore_ascii_case("none") {
            UnderlineKind::None
        } else {
            UnderlineKind::Bottom
        });
    }
    if let Some(st) = attr_val(e, b"text-line-through-style") {
        tp.strikeout = Some(!st.eq_ignore_ascii_case("none"));
    }
    if let Some(col) = attr_val(e, b"color").and_then(|s| ColorRef::from_hex(&s)) {
        tp.text_color = Some(col);
    }
    if let Some(bg) = attr_val(e, b"background-color") {
        if bg.eq_ignore_ascii_case("transparent") {
            tp.shade_color = Some(None);
        } else if let Some(col) = ColorRef::from_hex(&bg) {
            tp.shade_color = Some(Some(col));
        }
    }
    if let Some(pos) = attr_val(e, b"text-position") {
        let low = pos.to_ascii_lowercase();
        if low.starts_with("super") || low.starts_with('+') || low.starts_with("33%") {
            tp.superscript = Some(true);
            tp.subscript = Some(false);
        } else if low.starts_with("sub") || low.starts_with('-') {
            tp.superscript = Some(false);
            tp.subscript = Some(true);
        }
    }
}

fn apply_odt_cell_props(e: &BytesStart<'_>, cp: &mut OdtCellProps) {
    if let Some(b) = attr_val(e, b"border") {
        let edge = parse_fo_border(&b);
        cp.border_left = Some(edge);
        cp.border_right = Some(edge);
        cp.border_top = Some(edge);
        cp.border_bottom = Some(edge);
    }
    if let Some(b) = attr_val(e, b"border-left") {
        cp.border_left = Some(parse_fo_border(&b));
    }
    if let Some(b) = attr_val(e, b"border-right") {
        cp.border_right = Some(parse_fo_border(&b));
    }
    if let Some(b) = attr_val(e, b"border-top") {
        cp.border_top = Some(parse_fo_border(&b));
    }
    if let Some(b) = attr_val(e, b"border-bottom") {
        cp.border_bottom = Some(parse_fo_border(&b));
    }
    if let Some(bg) = attr_val(e, b"background-color").and_then(|s| ColorRef::from_hex(&s)) {
        cp.background_color = Some(bg);
    }
    if let Some(va) = attr_val(e, b"vertical-align") {
        cp.vertical_align = Some(match va.to_ascii_lowercase().as_str() {
            "top" => VerticalAlign::Top,
            "bottom" => VerticalAlign::Bottom,
            _ => VerticalAlign::Center,
        });
    }
    if let Some(pad) = attr_val(e, b"padding").and_then(|s| parse_length_to_hwp(&s)) {
        cp.padding = Some(Margins::uniform(pad));
    }
}

fn apply_odt_page_layout(e: &BytesStart<'_>, pd: &mut PageDef) {
    let orient = attr_val(e, b"print-orientation")
        .map(|o| o.eq_ignore_ascii_case("landscape"))
        .unwrap_or(false);
    pd.landscape = orient;
    if let (Some(w), Some(h)) = (
        attr_val(e, b"page-width").and_then(|s| parse_length_to_hwp(&s)),
        attr_val(e, b"page-height").and_then(|s| parse_length_to_hwp(&s)),
    ) {
        if orient {
            pd.width = h;
            pd.height = w;
        } else {
            pd.width = w;
            pd.height = h;
        }
    }
    if let Some(v) = attr_val(e, b"margin-left").and_then(|s| parse_length_to_hwp(&s)) {
        pd.margins.left = v;
    }
    if let Some(v) = attr_val(e, b"margin-right").and_then(|s| parse_length_to_hwp(&s)) {
        pd.margins.right = v;
    }
    if let Some(v) = attr_val(e, b"margin-top").and_then(|s| parse_length_to_hwp(&s)) {
        pd.margins.top = v;
    }
    if let Some(v) = attr_val(e, b"margin-bottom").and_then(|s| parse_length_to_hwp(&s)) {
        pd.margins.bottom = v;
    }
}

fn parse_odt_meta(xml: &str) -> DocumentSummary {
    let mut summary = DocumentSummary::default();
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut current: Option<String> = None;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                current =
                    Some(String::from_utf8_lossy(e.local_name().as_ref().as_bytes()).into_owned());
            }
            Ok(Event::End(_)) => current = None,
            Ok(Event::Text(t)) => {
                if let Some(tag) = current.as_deref() {
                    let val: &str = t.as_ref();
                    match tag {
                        "title" => summary.title.push_str(val),
                        "creator" | "initial-creator" => {
                            if summary.author.is_empty() {
                                summary.author.push_str(val);
                            }
                        }
                        "subject" => summary.subject.push_str(val),
                        "keyword" => {
                            if !summary.keywords.is_empty() {
                                summary.keywords.push_str(", ");
                            }
                            summary.keywords.push_str(val);
                        }
                        "creation-date" => summary.created.push_str(val),
                        "date" => summary.modified.push_str(val),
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
                        "creator" | "initial-creator" => {
                            if summary.author.is_empty() {
                                summary.author.push_str(&val);
                            }
                        }
                        "subject" => summary.subject.push_str(&val),
                        "keyword" => {
                            if !summary.keywords.is_empty() {
                                summary.keywords.push_str(", ");
                            }
                            summary.keywords.push_str(&val);
                        }
                        "creation-date" => summary.created.push_str(&val),
                        "date" => summary.modified.push_str(&val),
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

fn parse_odt_paragraph(
    start: &BytesStart<'_>,
    end_tag: &[u8],
    reader: &mut Reader<&[u8]>,
    ctx: &mut OdtParseContext,
    heading_override: Option<(HeadingKind, u8)>,
) -> Paragraph {
    let style_name = attr_val(start, b"style-name");
    let heading = heading_override.or_else(|| {
        if end_tag == b"h" {
            let lvl = attr_val(start, b"outline-level")
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(1)
                .saturating_sub(1)
                .min(5);
            Some((HeadingKind::Outline, lvl))
        } else {
            None
        }
    });

    let (para_shape_id, base_tp, page_break) =
        ctx.materialize_para_shape(style_name.as_deref(), heading);
    let base_cs_id = ctx.materialize_char_shape(&base_tp, None);

    let mut runs = Vec::new();
    parse_odt_inline_children(reader, end_tag, ctx, &base_tp, base_cs_id, &mut runs);

    Paragraph {
        para_shape_id,
        page_break,
        runs,
        ..Paragraph::default()
    }
}

fn parse_odt_inline_children(
    reader: &mut Reader<&[u8]>,
    end_tag: &[u8],
    ctx: &mut OdtParseContext,
    base_tp: &OdtTextProps,
    cur_cs_id: u16,
    out_runs: &mut Vec<Run>,
) {
    let mut buf = Vec::new();
    let push_text = |runs: &mut Vec<Run>, cs_id: u16, s: &str| {
        if s.is_empty() {
            return;
        }
        if let Some(prev) = runs.last_mut()
            && prev.control.is_none()
            && prev.char_shape_id == cs_id
        {
            prev.text.push_str(s);
        } else {
            runs.push(Run::text(cs_id, s));
        }
    };

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Text(t)) => {
                push_text(out_runs, cur_cs_id, t.as_ref());
            }
            Ok(Event::GeneralRef(r)) => {
                if let Some(decoded) = crate::zip_util::resolve_xml_general_ref(&r) {
                    push_text(out_runs, cur_cs_id, &decoded);
                }
            }
            Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"s" => {
                    let count = attr_val(&e, b"c")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(1)
                        .min(256);
                    push_text(out_runs, cur_cs_id, &" ".repeat(count));
                }
                b"tab" => {
                    out_runs.push(Run::control(cur_cs_id, InlineControl::Tab));
                }
                b"line-break" => {
                    out_runs.push(Run::control(cur_cs_id, InlineControl::LineBreak));
                }
                _ => {}
            },
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"span" => {
                    let span_style = attr_val(&e, b"style-name");
                    let mut child_tp = base_tp.clone();
                    if let Some(sn) = &span_style {
                        let (_, stp) = ctx.resolve_style(sn);
                        child_tp.overlay_from(&stp);
                    }
                    let child_cs = ctx.materialize_char_shape(&child_tp, None);
                    parse_odt_inline_children(reader, b"span", ctx, &child_tp, child_cs, out_runs);
                }
                b"a" => {
                    let href = attr_val(&e, b"href").unwrap_or_default();
                    let mut link_runs = Vec::new();
                    parse_odt_inline_children(
                        reader,
                        b"a",
                        ctx,
                        base_tp,
                        cur_cs_id,
                        &mut link_runs,
                    );
                    let display: String = link_runs.iter().map(|r| r.text.as_str()).collect();
                    let text = if display.is_empty() {
                        href.clone()
                    } else {
                        display
                    };
                    out_runs.push(Run::control(
                        cur_cs_id,
                        InlineControl::Field(FieldControl {
                            kind: FieldKind::Hyperlink,
                            name: text.clone(),
                            command: href,
                            instruction: String::new(),
                            text,
                        }),
                    ));
                }
                b"note" => {
                    let is_endnote = attr_val(&e, b"note-class")
                        .map(|c| c.eq_ignore_ascii_case("endnote"))
                        .unwrap_or(false);
                    let note = parse_odt_note(reader, ctx, is_endnote);
                    out_runs.push(Run::control(
                        cur_cs_id,
                        InlineControl::Footnote(Box::new(note)),
                    ));
                }
                b"frame" => {
                    if let Some(pic) = parse_odt_frame(&e, reader, ctx) {
                        out_runs.push(Run::control(cur_cs_id, InlineControl::Picture(pic)));
                    }
                }
                b"s" => {
                    let count = attr_val(&e, b"c")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(1)
                        .min(256);
                    push_text(out_runs, cur_cs_id, &" ".repeat(count));
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == end_tag => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_odt_note(
    reader: &mut Reader<&[u8]>,
    ctx: &mut OdtParseContext,
    is_endnote: bool,
) -> FootnoteObject {
    let mut buf = Vec::new();
    let mut citation = String::new();
    let mut in_citation = false;
    let mut in_body = false;
    let mut paras = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"note-citation" => in_citation = true,
                b"note-body" => in_body = true,
                b"p" if in_body => {
                    paras.push(parse_odt_paragraph(&e, b"p", reader, ctx, None));
                }
                _ => {}
            },
            Ok(Event::Text(t)) if in_citation => {
                citation.push_str(t.as_ref());
            }
            Ok(Event::GeneralRef(r)) if in_citation => {
                if let Some(val) = crate::zip_util::resolve_xml_general_ref(&r) {
                    citation.push_str(&val);
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"note-citation" => in_citation = false,
                b"note-body" => in_body = false,
                b"note" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let number = citation.trim().parse::<u16>().unwrap_or_else(|_| {
        let n = ctx.next_footnote_num;
        ctx.next_footnote_num = ctx.next_footnote_num.saturating_add(1);
        n
    });
    if number >= ctx.next_footnote_num {
        ctx.next_footnote_num = number.saturating_add(1);
    }
    if paras.is_empty() {
        paras.push(Paragraph::default());
    }
    FootnoteObject {
        number,
        is_endnote,
        paragraphs: paras,
    }
}

fn parse_odt_frame(
    frame_start: &BytesStart<'_>,
    reader: &mut Reader<&[u8]>,
    ctx: &OdtParseContext,
) -> Option<PictureObject> {
    let width_opt = attr_val(frame_start, b"width").and_then(|s| parse_length_to_hwp(&s));
    let height_opt = attr_val(frame_start, b"height").and_then(|s| parse_length_to_hwp(&s));
    let mut alt_text = attr_val(frame_start, b"name").unwrap_or_default();
    let mut image_href: Option<String> = None;
    let mut in_title = false;
    let mut title_acc = String::new();
    let mut buf = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"image" => {
                    if image_href.is_none() {
                        image_href = attr_val(&e, b"href");
                    }
                }
                b"title" | b"desc" => in_title = true,
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if e.local_name().as_ref().as_bytes() == b"image" && image_href.is_none() {
                    image_href = attr_val(&e, b"href");
                }
            }
            Ok(Event::Text(t)) if in_title => {
                title_acc.push_str(t.as_ref());
            }
            Ok(Event::GeneralRef(r)) if in_title => {
                if let Some(v) = crate::zip_util::resolve_xml_general_ref(&r) {
                    title_acc.push_str(&v);
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"title" | b"desc" => in_title = false,
                b"frame" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    if !title_acc.trim().is_empty() {
        alt_text = title_acc.trim().to_string();
    }
    let href = image_href?;
    let bin_item_id = ctx.resolve_picture(&href)?;
    let (def_w, def_h) = ctx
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
        width: width_opt.filter(|u| u.raw() > 0).unwrap_or(def_w),
        height: height_opt.filter(|u| u.raw() > 0).unwrap_or(def_h),
        treat_as_char: true,
        wrap_mode: TextWrapMode::TopAndBottom,
        alt_text,
    })
}

fn parse_odt_list(
    list_start: &BytesStart<'_>,
    reader: &mut Reader<&[u8]>,
    ctx: &mut OdtParseContext,
    inherited_kind: Option<HeadingKind>,
    level: u8,
    out_paras: &mut Vec<Paragraph>,
) {
    let style_name = attr_val(list_start, b"style-name");
    let kind = style_name
        .as_deref()
        .and_then(|sn| ctx.list_styles.get(sn).copied())
        .or_else(|| {
            style_name.as_deref().map(|sn| {
                if sn.to_ascii_lowercase().contains("num") {
                    HeadingKind::Number
                } else {
                    HeadingKind::Bullet
                }
            })
        })
        .or(inherited_kind)
        .unwrap_or(HeadingKind::Bullet);

    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"p" => {
                    let p = parse_odt_paragraph(&e, b"p", reader, ctx, Some((kind, level.min(6))));
                    out_paras.push(p);
                }
                b"h" => {
                    let p = parse_odt_paragraph(&e, b"h", reader, ctx, None);
                    out_paras.push(p);
                }
                b"list" => {
                    parse_odt_list(
                        &e,
                        reader,
                        ctx,
                        Some(kind),
                        level.saturating_add(1),
                        out_paras,
                    );
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"list" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_odt_table(
    tbl_start: &BytesStart<'_>,
    reader: &mut Reader<&[u8]>,
    ctx: &mut OdtParseContext,
) -> Table {
    let tbl_style_name = attr_val(tbl_start, b"style-name");
    let tbl_width_opt = tbl_style_name
        .as_deref()
        .and_then(|sn| ctx.styles.get(sn))
        .and_then(|st| st.table_width);

    let mut buf = Vec::new();
    let mut col_widths: Vec<HwpUnit> = Vec::new();
    let mut rows: Vec<TableRow> = Vec::new();
    let mut in_header_rows = false;
    let mut repeat_header = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"table-column" => {
                    let repeat = attr_val(&e, b"number-columns-repeated")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(1)
                        .min(64);
                    let w = attr_val(&e, b"style-name")
                        .and_then(|sn| ctx.styles.get(&sn))
                        .and_then(|st| st.col_width)
                        .unwrap_or_else(|| HwpUnit::from_mm(35.0));
                    for _ in 0..repeat {
                        col_widths.push(w);
                    }
                }
                b"table-header-rows" => {
                    in_header_rows = true;
                    repeat_header = true;
                }
                b"table-row" => {
                    let row_idx = rows.len() as u16;
                    let row =
                        parse_odt_table_row(reader, ctx, row_idx, in_header_rows, &col_widths);
                    rows.push(row);
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => {
                if e.local_name().as_ref().as_bytes() == b"table-column" {
                    let repeat = attr_val(&e, b"number-columns-repeated")
                        .and_then(|s| s.parse::<usize>().ok())
                        .unwrap_or(1)
                        .min(64);
                    let w = attr_val(&e, b"style-name")
                        .and_then(|sn| ctx.styles.get(&sn))
                        .and_then(|st| st.col_width)
                        .unwrap_or_else(|| HwpUnit::from_mm(35.0));
                    for _ in 0..repeat {
                        col_widths.push(w);
                    }
                }
            }
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"table-header-rows" => in_header_rows = false,
                b"table" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    let max_row_cols = rows
        .iter()
        .map(|r| {
            r.cells
                .iter()
                .map(|c| c.col.saturating_add(c.col_span))
                .max()
                .unwrap_or(0)
        })
        .max()
        .unwrap_or(1);
    let col_count = (col_widths.len() as u16).max(max_row_cols).max(1);
    let row_count = rows.len() as u16;
    let width = tbl_width_opt.unwrap_or_else(|| {
        let sum = col_widths.iter().fold(HwpUnit::ZERO, |acc, &w| acc + w);
        if sum.raw() > 0 {
            sum
        } else {
            HwpUnit::from_mm(150.0)
        }
    });
    let height = HwpUnit::new(HwpUnit::from_mm(8.0).raw() * i32::from(row_count.max(1)));
    let id = ctx.next_table_id;
    ctx.next_table_id = ctx.next_table_id.saturating_add(1);

    Table {
        id,
        row_count,
        col_count,
        width,
        height,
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
        border_fill_id: 1,
        rows,
    }
}

fn parse_odt_table_row(
    reader: &mut Reader<&[u8]>,
    ctx: &mut OdtParseContext,
    row_idx: u16,
    is_header: bool,
    col_widths: &[HwpUnit],
) -> TableRow {
    let mut buf = Vec::new();
    let mut cells = Vec::new();
    let mut col_cursor = 0u16;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"table-cell" => {
                    let cell = parse_odt_table_cell(
                        &e, false, reader, ctx, row_idx, col_cursor, is_header, col_widths,
                    );
                    col_cursor = col_cursor.saturating_add(1);
                    cells.push(cell);
                }
                b"covered-table-cell" => {
                    let repeat = attr_val(&e, b"number-columns-repeated")
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(1);
                    skip_element(reader, b"covered-table-cell");
                    col_cursor = col_cursor.saturating_add(repeat);
                }
                _ => {}
            },
            Ok(Event::Empty(e)) => match e.local_name().as_ref().as_bytes() {
                b"table-cell" => {
                    let repeat = attr_val(&e, b"number-columns-repeated")
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(1)
                        .min(32);
                    for _ in 0..repeat {
                        let cell = parse_odt_table_cell(
                            &e, true, reader, ctx, row_idx, col_cursor, is_header, col_widths,
                        );
                        col_cursor = col_cursor.saturating_add(1);
                        cells.push(cell);
                    }
                }
                b"covered-table-cell" => {
                    let repeat = attr_val(&e, b"number-columns-repeated")
                        .and_then(|s| s.parse::<u16>().ok())
                        .unwrap_or(1);
                    col_cursor = col_cursor.saturating_add(repeat);
                }
                _ => {}
            },
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"table-row" => break,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    TableRow { cells }
}

#[allow(clippy::too_many_arguments)]
fn parse_odt_table_cell(
    start: &BytesStart<'_>,
    is_empty: bool,
    reader: &mut Reader<&[u8]>,
    ctx: &mut OdtParseContext,
    row_idx: u16,
    col_cursor: u16,
    is_header: bool,
    col_widths: &[HwpUnit],
) -> TableCell {
    let col_span = attr_val(start, b"number-columns-spanned")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(1)
        .max(1);
    let row_span = attr_val(start, b"number-rows-spanned")
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(1)
        .max(1);
    let style_name = attr_val(start, b"style-name");

    let mut bf = BorderFill::solid_box(1, None);
    let mut vertical_align = VerticalAlign::Center;
    let mut margin = Margins {
        left: HwpUnit::from_mm(1.8),
        right: HwpUnit::from_mm(1.8),
        top: HwpUnit::from_mm(1.0),
        bottom: HwpUnit::from_mm(1.0),
    };
    if let Some(sn) = style_name.as_deref()
        && let Some(st) = ctx.styles.get(sn)
    {
        if let Some(e) = st.cell.border_left {
            bf.left = e;
        }
        if let Some(e) = st.cell.border_right {
            bf.right = e;
        }
        if let Some(e) = st.cell.border_top {
            bf.top = e;
        }
        if let Some(e) = st.cell.border_bottom {
            bf.bottom = e;
        }
        if let Some(bg) = st.cell.background_color {
            bf.background_color = Some(bg);
        }
        if let Some(va) = st.cell.vertical_align {
            vertical_align = va;
        }
        if let Some(pad) = st.cell.padding {
            margin = pad;
        }
    }
    let border_fill_id = ensure_border_fill(&mut ctx.doc_info, bf);

    let mut paragraphs = Vec::new();
    if !is_empty {
        let mut buf = Vec::new();
        loop {
            match reader.read_event_into(&mut buf) {
                Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                    b"p" => paragraphs.push(parse_odt_paragraph(&e, b"p", reader, ctx, None)),
                    b"h" => paragraphs.push(parse_odt_paragraph(&e, b"h", reader, ctx, None)),
                    b"list" => parse_odt_list(&e, reader, ctx, None, 0, &mut paragraphs),
                    b"table" => {
                        let nested = parse_odt_table(&e, reader, ctx);
                        paragraphs.push(Paragraph::with_table(nested));
                    }
                    _ => {}
                },
                Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"table-cell" => break,
                Ok(Event::Eof) | Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    if paragraphs.is_empty() {
        paragraphs.push(Paragraph::default());
    }

    let mut width = HwpUnit::ZERO;
    for c in col_cursor..col_cursor.saturating_add(col_span) {
        if let Some(&cw) = col_widths.get(c as usize) {
            width = width + cw;
        }
    }
    if width.raw() <= 0 {
        width = HwpUnit::from_mm(35.0 * f64::from(col_span));
    }

    TableCell {
        col: col_cursor,
        row: row_idx,
        col_span,
        row_span,
        width,
        height: HwpUnit::from_mm(8.0 * f64::from(row_span)),
        border_fill_id,
        margin,
        vertical_align,
        is_header,
        formula: None,
        paragraphs,
    }
}

fn skip_element(reader: &mut Reader<&[u8]>, tag: &[u8]) {
    let mut buf = Vec::new();
    let mut depth = 1usize;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) if e.local_name().as_ref().as_bytes() == tag => depth += 1,
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == tag => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }
}

fn parse_odt_master_headers_footers(
    styles_xml: &str,
    ctx: &mut OdtParseContext,
) -> (Vec<HeaderFooter>, Vec<HeaderFooter>) {
    let mut headers = Vec::new();
    let mut footers = Vec::new();
    let mut reader = Reader::from_str(styles_xml);
    let mut buf = Vec::new();
    let mut in_header = false;
    let mut in_footer = false;
    let mut cur_paras: Vec<Paragraph> = Vec::new();

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => match e.local_name().as_ref().as_bytes() {
                b"header" => {
                    in_header = true;
                    cur_paras.clear();
                }
                b"footer" => {
                    in_footer = true;
                    cur_paras.clear();
                }
                b"p" if in_header || in_footer => {
                    cur_paras.push(parse_odt_paragraph(&e, b"p", &mut reader, ctx, None));
                }
                _ => {}
            },
            Ok(Event::End(e)) => match e.local_name().as_ref().as_bytes() {
                b"header" if in_header => {
                    in_header = false;
                    if !cur_paras.is_empty() {
                        headers.push(HeaderFooter {
                            is_footer: false,
                            target: ApplyPageTarget::Both,
                            paragraphs: std::mem::take(&mut cur_paras),
                        });
                    }
                }
                b"footer" if in_footer => {
                    in_footer = false;
                    if !cur_paras.is_empty() {
                        footers.push(HeaderFooter {
                            is_footer: true,
                            target: ApplyPageTarget::Both,
                            paragraphs: std::mem::take(&mut cur_paras),
                        });
                    }
                }
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
        buf.clear();
    }

    (headers, footers)
}

/// Parse an OASIS OpenDocument Text 1.2 (`.odt`) package into an `hwp2x` [`Document`].
pub fn parse_odt(bytes: &[u8]) -> Result<Document> {
    let (mut archive, mut budget) = InteropZipBudget::open_checked(bytes, "ODT")?;

    let content_xml =
        read_zip_text(&mut archive, &mut budget, "content.xml")?.ok_or_else(|| {
            Hwp2xError::InvalidFormat("ODT package missing required content.xml".to_string())
        })?;

    let summary = read_zip_text(&mut archive, &mut budget, "meta.xml")?
        .map(|xml| parse_odt_meta(&xml))
        .unwrap_or_default();

    let mut ctx = OdtParseContext::new();

    // Load Pictures/* deterministically with fail-closed byte bounds
    let mut pic_names: Vec<String> = (0..archive.len())
        .filter_map(|i| {
            archive
                .by_index_raw(i)
                .ok()
                .and_then(|f| f.name().ok().map(|n| n.into_owned()))
        })
        .filter(|n| n.starts_with("Pictures/") && !n.ends_with('/'))
        .collect();
    pic_names.sort();
    for path in pic_names {
        if let Some(data) = budget.read_bytes(&mut archive, &path)? {
            let file_name = path.rsplit('/').next().unwrap_or(&path).to_string();
            let ext = file_name
                .rsplit('.')
                .next()
                .filter(|s| *s != file_name)
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| detect_image_ext(&data).to_string());
            let id = push_bin_data(&mut ctx.doc_info, file_name, ext, data);
            ctx.pictures.insert(path, id);
        }
    }

    let styles_xml = read_zip_text(&mut archive, &mut budget, "styles.xml")?;
    if let Some(ref sxml) = styles_xml {
        parse_odt_styles_block(sxml, &mut ctx);
    }
    parse_odt_styles_block(&content_xml, &mut ctx);

    let (headers, footers) = styles_xml
        .as_deref()
        .map(|sxml| parse_odt_master_headers_footers(sxml, &mut ctx))
        .unwrap_or_default();

    // Parse office:body / office:text
    let mut paragraphs = Vec::new();
    let mut reader = Reader::from_str(&content_xml);
    let mut buf = Vec::new();
    let mut in_text = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                if !in_text {
                    if e.local_name().as_ref().as_bytes() == b"text" {
                        in_text = true;
                    }
                } else {
                    match e.local_name().as_ref().as_bytes() {
                        b"p" => paragraphs.push(parse_odt_paragraph(
                            &e,
                            b"p",
                            &mut reader,
                            &mut ctx,
                            None,
                        )),
                        b"h" => paragraphs.push(parse_odt_paragraph(
                            &e,
                            b"h",
                            &mut reader,
                            &mut ctx,
                            None,
                        )),
                        b"list" => {
                            parse_odt_list(&e, &mut reader, &mut ctx, None, 0, &mut paragraphs)
                        }
                        b"table" => {
                            let tbl = parse_odt_table(&e, &mut reader, &mut ctx);
                            paragraphs.push(Paragraph::with_table(tbl));
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::Empty(e)) if in_text => {
                if e.local_name().as_ref().as_bytes() == b"p" {
                    let style_name = attr_val(&e, b"style-name");
                    let (ps_id, _, pb) = ctx.materialize_para_shape(style_name.as_deref(), None);
                    paragraphs.push(Paragraph {
                        para_shape_id: ps_id,
                        page_break: pb,
                        ..Paragraph::default()
                    });
                }
            }
            Ok(Event::End(e)) if e.local_name().as_ref().as_bytes() == b"text" => {
                in_text = false;
            }
            Ok(Event::Eof) => break,
            Err(e) => return Err(Hwp2xError::Xml(e)),
            _ => {}
        }
        buf.clear();
    }

    if paragraphs.is_empty() {
        paragraphs.push(Paragraph::default());
    }

    let section = Section {
        index: 0,
        page_def: ctx.page_def,
        column_def: ColumnDef::default(),
        vertical_mode: Default::default(),
        headers,
        footers,
        master_pages: Vec::new(),
        paragraphs,
    };

    Ok(Document {
        format: DocumentFormat::Synthetic,
        version: DocumentVersion::default(),
        summary,
        doc_info: ctx.doc_info,
        sections: vec![section],
        unsupported_elements: Vec::new(),
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// ODT Exporter
// ─────────────────────────────────────────────────────────────────────────────

struct OdtExportState<'a> {
    doc: &'a Document,
    auto_styles: Vec<String>,
    para_style_map: BTreeMap<(u16, bool), String>,
    text_style_map: BTreeMap<u16, String>,
    cell_style_map: BTreeMap<(u16, u8), String>,
    pictures: BTreeMap<u16, (String, String, Vec<u8>)>, // bin_id -> (zip_path, mime, data)
    next_tbl_idx: usize,
    next_fn_idx: usize,
    next_frame_idx: usize,
}

impl<'a> OdtExportState<'a> {
    fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            auto_styles: Vec::new(),
            para_style_map: BTreeMap::new(),
            text_style_map: BTreeMap::new(),
            cell_style_map: BTreeMap::new(),
            pictures: BTreeMap::new(),
            next_tbl_idx: 1,
            next_fn_idx: 1,
            next_frame_idx: 1,
        }
    }

    fn ensure_para_style(&mut self, para_shape_id: u16, page_break: bool) -> String {
        let key = (para_shape_id, page_break);
        if let Some(name) = self.para_style_map.get(&key) {
            return name.clone();
        }
        let ps = self.doc.doc_info.para_shape(para_shape_id);
        let name = format!("P{}", self.para_style_map.len() + 1);
        let align = match ps.alignment {
            Alignment::Left => "left",
            Alignment::Right => "right",
            Alignment::Center => "center",
            Alignment::Justify | Alignment::Distribute | Alignment::DistributeSpace => "justify",
        };
        let mut attrs = format!("fo:text-align=\"{align}\"");
        if ps.margin_left.raw() != 0 {
            attrs.push_str(&format!(
                " fo:margin-left=\"{:.2}mm\"",
                ps.margin_left.to_mm()
            ));
        }
        if ps.margin_right.raw() != 0 {
            attrs.push_str(&format!(
                " fo:margin-right=\"{:.2}mm\"",
                ps.margin_right.to_mm()
            ));
        }
        if ps.indent.raw() != 0 {
            attrs.push_str(&format!(" fo:text-indent=\"{:.2}mm\"", ps.indent.to_mm()));
        }
        if ps.space_before.raw() != 0 {
            attrs.push_str(&format!(
                " fo:margin-top=\"{:.2}pt\"",
                ps.space_before.to_pt()
            ));
        }
        if ps.space_after.raw() != 0 {
            attrs.push_str(&format!(
                " fo:margin-bottom=\"{:.2}pt\"",
                ps.space_after.to_pt()
            ));
        }
        match ps.line_spacing_kind {
            LineSpacingKind::Fixed => {
                attrs.push_str(&format!(
                    " fo:line-height=\"{:.2}pt\"",
                    HwpUnit::new(ps.line_spacing_value).to_pt()
                ));
            }
            _ => {
                let pct = if ps.line_spacing_value > 0 {
                    ps.line_spacing_value
                } else {
                    160
                };
                attrs.push_str(&format!(" fo:line-height=\"{pct}%\""));
            }
        }
        if page_break || ps.page_break_before {
            attrs.push_str(" fo:break-before=\"page\"");
        }
        if ps.keep_with_next {
            attrs.push_str(" fo:keep-with-next=\"always\"");
        }
        if ps.keep_lines_together {
            attrs.push_str(" fo:keep-together=\"always\"");
        }
        let parent = if ps.heading_kind == HeadingKind::Outline {
            format!("Heading_20_{}", ps.heading_level.min(5) + 1)
        } else {
            "Standard".to_string()
        };
        self.auto_styles.push(format!(
            "<style:style style:name=\"{name}\" style:family=\"paragraph\" style:parent-style-name=\"{parent}\">\
             <style:paragraph-properties {attrs}/></style:style>"
        ));
        self.para_style_map.insert(key, name.clone());
        name
    }

    fn ensure_text_style(&mut self, char_shape_id: u16) -> String {
        if let Some(name) = self.text_style_map.get(&char_shape_id) {
            return name.clone();
        }
        let cs = self.doc.doc_info.char_shape(char_shape_id);
        let name = format!("T{}", self.text_style_map.len() + 1);
        let font = xml_escape(self.doc.doc_info.font_name(cs.font_ids[0]));
        let sz_pt = cs.base_size.to_pt().max(4.0);
        let mut attrs = format!(
            "style:font-name=\"{font}\" style:font-name-asian=\"{font}\" \
             fo:font-size=\"{sz_pt:.1}pt\" style:font-size-asian=\"{sz_pt:.1}pt\""
        );
        if cs.bold {
            attrs.push_str(" fo:font-weight=\"bold\" style:font-weight-asian=\"bold\"");
        }
        if cs.italic {
            attrs.push_str(" fo:font-style=\"italic\" style:font-style-asian=\"italic\"");
        }
        if cs.underline != UnderlineKind::None {
            attrs.push_str(
                " style:text-underline-style=\"solid\" style:text-underline-width=\"auto\" style:text-underline-color=\"font-color\"",
            );
        }
        if cs.strikeout {
            attrs.push_str(" style:text-line-through-style=\"solid\"");
        }
        if cs.text_color != ColorRef::BLACK {
            attrs.push_str(&format!(" fo:color=\"{}\"", cs.text_color.to_css_hex()));
        }
        if let Some(bg) = cs.shade_color {
            attrs.push_str(&format!(" fo:background-color=\"{}\"", bg.to_css_hex()));
        }
        if cs.superscript {
            attrs.push_str(" style:text-position=\"super 58%\"");
        } else if cs.subscript {
            attrs.push_str(" style:text-position=\"sub 58%\"");
        }
        self.auto_styles.push(format!(
            "<style:style style:name=\"{name}\" style:family=\"text\">\
             <style:text-properties {attrs}/></style:style>"
        ));
        self.text_style_map.insert(char_shape_id, name.clone());
        name
    }

    fn ensure_cell_style(&mut self, bf_id: u16, va: VerticalAlign) -> String {
        let va_code = match va {
            VerticalAlign::Top => 0,
            VerticalAlign::Center => 1,
            VerticalAlign::Bottom => 2,
        };
        let key = (bf_id, va_code);
        if let Some(name) = self.cell_style_map.get(&key) {
            return name.clone();
        }
        let bf = self.doc.doc_info.border_fill(bf_id);
        let name = format!("TC{}", self.cell_style_map.len() + 1);
        let va_str = match va {
            VerticalAlign::Top => "top",
            VerticalAlign::Center => "middle",
            VerticalAlign::Bottom => "bottom",
        };
        let mut attrs = format!(
            "fo:padding=\"1.5mm\" style:vertical-align=\"{va_str}\" \
             fo:border-left=\"{}\" fo:border-right=\"{}\" fo:border-top=\"{}\" fo:border-bottom=\"{}\"",
            edge_to_fo(&bf.left),
            edge_to_fo(&bf.right),
            edge_to_fo(&bf.top),
            edge_to_fo(&bf.bottom),
        );
        if let Some(bg) = bf.background_color {
            attrs.push_str(&format!(" fo:background-color=\"{}\"", bg.to_css_hex()));
        }
        self.auto_styles.push(format!(
            "<style:style style:name=\"{name}\" style:family=\"table-cell\">\
             <style:table-cell-properties {attrs}/></style:style>"
        ));
        self.cell_style_map.insert(key, name.clone());
        name
    }

    fn ensure_picture(&mut self, bin_id: u16) -> Option<String> {
        if let Some((path, _, _)) = self.pictures.get(&bin_id) {
            return Some(path.clone());
        }
        let item = self.doc.doc_info.bin_data.iter().find(|b| b.id == bin_id)?;
        let ext = normalized_bin_ext(item);
        let mime = mime_from_ext(&ext).to_string();
        let path = format!("Pictures/image{bin_id}.{ext}");
        self.pictures
            .insert(bin_id, (path.clone(), mime, item.data.clone()));
        Some(path)
    }

    fn emit_inline_runs(&mut self, p: &Paragraph, allow_notes: bool) -> String {
        let mut out = String::new();
        for run in &p.runs {
            let tstyle = self.ensure_text_style(run.char_shape_id);
            if !run.text.is_empty() {
                out.push_str(&format!(
                    "<text:span text:style-name=\"{tstyle}\">{}</text:span>",
                    encode_odt_text(&run.text)
                ));
            }
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Tab => out.push_str("<text:tab/>"),
                    InlineControl::LineBreak => out.push_str("<text:line-break/>"),
                    InlineControl::Field(f) => {
                        let display = if !f.text.is_empty() {
                            &f.text
                        } else if !f.instruction.is_empty() {
                            &f.instruction
                        } else {
                            &f.name
                        };
                        if f.kind == FieldKind::Hyperlink {
                            let url = f.command.split(';').next().unwrap_or(&f.command);
                            out.push_str(&format!(
                                "<text:a xlink:type=\"simple\" xlink:href=\"{}\">{}</text:a>",
                                xml_escape(url),
                                encode_odt_text(display)
                            ));
                        } else if !display.is_empty() {
                            out.push_str(&format!(
                                "<text:span text:style-name=\"{tstyle}\">{}</text:span>",
                                encode_odt_text(display)
                            ));
                        }
                    }
                    InlineControl::Footnote(fn_obj) if allow_notes => {
                        let fn_idx = self.next_fn_idx;
                        self.next_fn_idx += 1;
                        let nclass = if fn_obj.is_endnote {
                            "endnote"
                        } else {
                            "footnote"
                        };
                        let citation = if fn_obj.number > 0 {
                            fn_obj.number.to_string()
                        } else {
                            fn_idx.to_string()
                        };
                        out.push_str(&format!(
                            "<text:note text:id=\"ftn{fn_idx}\" text:note-class=\"{nclass}\">\
                             <text:note-citation>{citation}</text:note-citation><text:note-body>"
                        ));
                        if fn_obj.paragraphs.is_empty() {
                            out.push_str("<text:p text:style-name=\"Footnote\"/>");
                        } else {
                            for fp in &fn_obj.paragraphs {
                                let inner = self.emit_inline_runs(fp, false);
                                out.push_str(&format!(
                                    "<text:p text:style-name=\"Footnote\">{inner}</text:p>"
                                ));
                            }
                        }
                        out.push_str("</text:note-body></text:note>");
                    }
                    InlineControl::Picture(pic) => {
                        if let Some(href) = self.ensure_picture(pic.bin_item_id) {
                            let fidx = self.next_frame_idx;
                            self.next_frame_idx += 1;
                            let w_mm = pic.width.to_mm().max(5.0);
                            let h_mm = pic.height.to_mm().max(5.0);
                            let title = if pic.alt_text.is_empty() {
                                String::new()
                            } else {
                                format!("<svg:title>{}</svg:title>", xml_escape(&pic.alt_text))
                            };
                            out.push_str(&format!(
                                "<draw:frame draw:style-name=\"fr1\" draw:name=\"Image{fidx}\" \
                                 text:anchor-type=\"as-char\" svg:width=\"{w_mm:.2}mm\" svg:height=\"{h_mm:.2}mm\">\
                                 <draw:image xlink:href=\"{}\" xlink:type=\"simple\" xlink:show=\"embed\" xlink:actuate=\"onLoad\"/>\
                                 {title}</draw:frame>",
                                xml_escape(&href)
                            ));
                        }
                    }
                    InlineControl::Equation(eq) => {
                        out.push_str(&format!(
                            "<text:span text:style-name=\"{tstyle}\">{}</text:span>",
                            encode_odt_text(&eq.script)
                        ));
                    }
                    InlineControl::TextBox(tb) => {
                        for tp in &tb.paragraphs {
                            out.push_str(&self.emit_inline_runs(tp, false));
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for sp in &sh.paragraphs {
                            out.push_str(&self.emit_inline_runs(sp, false));
                        }
                    }
                    _ => {}
                }
            }
        }
        out
    }

    fn emit_blocks(&mut self, paras: &[Paragraph]) -> String {
        let mut out = String::new();
        let mut list_stack: Vec<HeadingKind> = Vec::new();

        let close_lists = |out: &mut String, stack: &mut Vec<HeadingKind>, target_depth: usize| {
            while stack.len() > target_depth {
                out.push_str("</text:list-item></text:list>");
                stack.pop();
            }
        };

        for p in paras {
            // Standalone table
            if p.runs.len() == 1
                && p.runs[0].text.is_empty()
                && let Some(InlineControl::Table(tbl)) = &p.runs[0].control
            {
                close_lists(&mut out, &mut list_stack, 0);
                out.push_str(&self.emit_table(tbl));
                continue;
            }

            let ps = self.doc.doc_info.para_shape(p.para_shape_id);
            let pstyle = self.ensure_para_style(p.para_shape_id, p.page_break);

            match ps.heading_kind {
                HeadingKind::Bullet | HeadingKind::Number => {
                    let target_depth = usize::from(ps.heading_level) + 1;
                    let list_style = if ps.heading_kind == HeadingKind::Number {
                        "L_number"
                    } else {
                        "L_bullet"
                    };

                    if list_stack.len() > target_depth {
                        close_lists(&mut out, &mut list_stack, target_depth);
                    }
                    if list_stack.len() == target_depth {
                        if list_stack.last().copied() != Some(ps.heading_kind) {
                            close_lists(&mut out, &mut list_stack, target_depth - 1);
                            out.push_str(&format!(
                                "<text:list text:style-name=\"{list_style}\"><text:list-item>"
                            ));
                            list_stack.push(ps.heading_kind);
                        } else {
                            out.push_str("</text:list-item><text:list-item>");
                        }
                    } else {
                        while list_stack.len() < target_depth {
                            out.push_str(&format!(
                                "<text:list text:style-name=\"{list_style}\"><text:list-item>"
                            ));
                            list_stack.push(ps.heading_kind);
                        }
                    }
                    let inner = self.emit_inline_runs(p, true);
                    out.push_str(&format!(
                        "<text:p text:style-name=\"{pstyle}\">{inner}</text:p>"
                    ));
                }
                HeadingKind::Outline => {
                    close_lists(&mut out, &mut list_stack, 0);
                    let lvl = ps.heading_level.min(5) + 1;
                    let inner = self.emit_inline_runs(p, true);
                    out.push_str(&format!(
                        "<text:h text:style-name=\"{pstyle}\" text:outline-level=\"{lvl}\">{inner}</text:h>"
                    ));
                }
                HeadingKind::None => {
                    close_lists(&mut out, &mut list_stack, 0);
                    // Handle inline table inside a paragraph cleanly
                    let has_table = p
                        .runs
                        .iter()
                        .any(|r| matches!(r.control, Some(InlineControl::Table(_))));
                    if has_table {
                        let inner = self.emit_inline_runs(p, true);
                        if !inner.is_empty() {
                            out.push_str(&format!(
                                "<text:p text:style-name=\"{pstyle}\">{inner}</text:p>"
                            ));
                        }
                        for tbl in p.tables() {
                            out.push_str(&self.emit_table(tbl));
                        }
                    } else {
                        let inner = self.emit_inline_runs(p, true);
                        out.push_str(&format!(
                            "<text:p text:style-name=\"{pstyle}\">{inner}</text:p>"
                        ));
                    }
                }
            }
        }

        close_lists(&mut out, &mut list_stack, 0);
        out
    }

    fn emit_table(&mut self, tbl: &Table) -> String {
        let tid = self.next_tbl_idx;
        self.next_tbl_idx += 1;
        let tname = format!("Table{tid}");
        let ncols = usize::from(tbl.col_count.max(1));
        let nrows = tbl.rows.len();
        let def_w = HwpUnit::new(tbl.width.raw().max(1000) / (ncols as i32));
        let mut col_widths = vec![def_w; ncols];
        for row in &tbl.rows {
            for cell in &row.cells {
                if cell.col_span <= 1 && (cell.col as usize) < ncols && cell.width.raw() > 0 {
                    col_widths[cell.col as usize] = cell.width;
                }
            }
        }

        self.auto_styles.push(format!(
            "<style:style style:name=\"{tname}\" style:family=\"table\">\
             <style:table-properties style:width=\"{:.2}mm\" table:align=\"left\"/></style:style>",
            tbl.width.to_mm().max(20.0)
        ));
        let mut col_decl = String::new();
        for (ci, cw) in col_widths.iter().enumerate() {
            let cname = format!("{tname}.C{ci}");
            self.auto_styles.push(format!(
                "<style:style style:name=\"{cname}\" style:family=\"table-column\">\
                 <style:table-column-properties style:column-width=\"{:.2}mm\"/></style:style>",
                cw.to_mm().max(5.0)
            ));
            col_decl.push_str(&format!(
                "<table:table-column table:style-name=\"{cname}\"/>"
            ));
        }

        let mut out =
            format!("<table:table table:name=\"{tname}\" table:style-name=\"{tname}\">{col_decl}");

        // Occupancy grid so covered cells emit `<table:covered-table-cell/>` per ODF 1.2 spec
        let mut covered = vec![vec![false; ncols]; nrows];
        let mut in_header_group = false;

        for r_idx in 0..nrows {
            let row = &tbl.rows[r_idx];
            let row_is_header = row.cells.iter().any(|c| c.is_header);
            if row_is_header && !in_header_group {
                out.push_str("<table:table-header-rows>");
                in_header_group = true;
            } else if !row_is_header && in_header_group {
                out.push_str("</table:table-header-rows>");
                in_header_group = false;
            }

            out.push_str("<table:table-row>");
            let mut by_col: BTreeMap<usize, &TableCell> = BTreeMap::new();
            for cell in &row.cells {
                by_col.insert(cell.col as usize, cell);
            }

            let mut c = 0usize;
            while c < ncols {
                if covered[r_idx][c] {
                    out.push_str("<table:covered-table-cell/>");
                    c += 1;
                    continue;
                }
                if let Some(&cell) = by_col.get(&c) {
                    let cs = usize::from(cell.col_span.max(1));
                    let rs = usize::from(cell.row_span.max(1));
                    for dr in 0..rs {
                        for dc in 0..cs {
                            if (dr > 0 || dc > 0) && r_idx + dr < nrows && c + dc < ncols {
                                covered[r_idx + dr][c + dc] = true;
                            }
                        }
                    }
                    let cstyle = self.ensure_cell_style(cell.border_fill_id, cell.vertical_align);
                    let mut span_attrs = String::new();
                    if cs > 1 {
                        span_attrs.push_str(&format!(" table:number-columns-spanned=\"{cs}\""));
                    }
                    if rs > 1 {
                        span_attrs.push_str(&format!(" table:number-rows-spanned=\"{rs}\""));
                    }
                    let inner = if cell.paragraphs.is_empty() {
                        "<text:p/>".to_string()
                    } else {
                        self.emit_blocks(&cell.paragraphs)
                    };
                    out.push_str(&format!(
                        "<table:table-cell table:style-name=\"{cstyle}\" office:value-type=\"string\"{span_attrs}>{inner}</table:table-cell>"
                    ));
                    // Emit covered-table-cell immediately for horizontally spanned columns in this row
                    for _ in 1..cs {
                        out.push_str("<table:covered-table-cell/>");
                    }
                    c += cs;
                } else {
                    out.push_str("<table:table-cell><text:p/></table:table-cell>");
                    c += 1;
                }
            }

            out.push_str("</table:table-row>");
        }
        if in_header_group {
            out.push_str("</table:table-header-rows>");
        }
        out.push_str("</table:table>");
        out
    }
}

fn edge_to_fo(edge: &BorderEdge) -> String {
    if edge.kind == BorderLineKind::None {
        return "none".to_string();
    }
    let style = match edge.kind {
        BorderLineKind::Dash | BorderLineKind::LongDash => "dashed",
        BorderLineKind::Dot | BorderLineKind::CircleDot => "dotted",
        BorderLineKind::DoubleSlim
        | BorderLineKind::SlimThick
        | BorderLineKind::ThickSlim
        | BorderLineKind::SlimThickSlim => "double",
        _ => "solid",
    };
    format!(
        "{:.2}pt {} {}",
        edge.width.to_pt().max(0.5),
        style,
        edge.color.to_css_hex()
    )
}

/// Encode text for ODF 1.2, preserving runs of 2+ spaces with `<text:s text:c="N"/>`.
fn encode_odt_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == ' ' {
            let mut count = 1usize;
            while chars.peek() == Some(&' ') {
                chars.next();
                count += 1;
            }
            out.push(' ');
            if count > 1 {
                out.push_str(&format!("<text:s text:c=\"{}\"/>", count - 1));
            }
        } else {
            match ch {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                '\t' => out.push_str("<text:tab/>"),
                '\n' => out.push_str("<text:line-break/>"),
                c if (c as u32) < 0x20 => {}
                c => out.push(c),
            }
        }
    }
    out
}

fn build_font_decls(doc: &Document) -> String {
    let mut seen = BTreeSet::new();
    let mut out = String::from("<office:font-face-decls>");
    for f in &doc.doc_info.fonts {
        if seen.insert(f.name.clone()) {
            let esc = xml_escape(&f.name);
            out.push_str(&format!(
                "<style:font-face style:name=\"{esc}\" svg:font-family=\"&apos;{esc}&apos;\"/>"
            ));
        }
    }
    out.push_str("</office:font-face-decls>");
    out
}

/// Export an `hwp2x` [`Document`] to a deterministic, ODF 1.2 compliant `.odt` ZIP archive.
pub fn export_odt(doc: &Document) -> Result<Vec<u8>> {
    let mut state = OdtExportState::new(doc);

    let mut all_paras: Vec<Paragraph> = Vec::new();
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let mut clone = p.clone();
            if s_idx > 0 && p_idx == 0 {
                clone.page_break = true;
            }
            all_paras.push(clone);
        }
    }
    if all_paras.is_empty() {
        all_paras.push(Paragraph::default());
    }

    let body_content = state.emit_blocks(&all_paras);
    let font_decls = build_font_decls(doc);

    let mut auto_styles_xml = String::from(
        "<office:automatic-styles>\
         <style:style style:name=\"fr1\" style:family=\"graphic\" style:parent-style-name=\"Graphics\">\
         <style:graphic-properties style:run-through=\"foreground\" style:wrap=\"none\"/></style:style>",
    );
    for st in &state.auto_styles {
        auto_styles_xml.push_str(st);
    }
    auto_styles_xml.push_str("</office:automatic-styles>");

    let content_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <office:document-content \
         xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
         xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" \
         xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" \
         xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" \
         xmlns:draw=\"urn:oasis:names:tc:opendocument:xmlns:drawing:1.0\" \
         xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" \
         xmlns:xlink=\"http://www.w3.org/1999/xlink\" \
         xmlns:svg=\"urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0\" \
         office:version=\"1.2\">\
         {font_decls}{auto_styles_xml}\
         <office:body><office:text>{body_content}</office:text></office:body>\
         </office:document-content>\n"
    );

    // Build styles.xml (page layout + headers/footers + list styles + named heading styles)
    let first_sec = doc.sections.first();
    let pd = first_sec.map(|s| s.page_def).unwrap_or_default();
    let orient = if pd.landscape {
        "landscape"
    } else {
        "portrait"
    };
    let mut header_xml = String::new();
    if let Some(sec) = first_sec
        && let Some(h) = sec.headers.first()
    {
        header_xml.push_str("<style:header>");
        for hp in &h.paragraphs {
            header_xml.push_str(&format!(
                "<text:p text:style-name=\"Standard\">{}</text:p>",
                encode_odt_text(&hp.plain_text())
            ));
        }
        header_xml.push_str("</style:header>");
    }
    let mut footer_xml = String::new();
    if let Some(sec) = first_sec
        && let Some(f) = sec.footers.first()
    {
        footer_xml.push_str("<style:footer>");
        for fp in &f.paragraphs {
            footer_xml.push_str(&format!(
                "<text:p text:style-name=\"Standard\">{}</text:p>",
                encode_odt_text(&fp.plain_text())
            ));
        }
        footer_xml.push_str("</style:footer>");
    }

    let mut named_styles = String::from(
        "<style:style style:name=\"Standard\" style:family=\"paragraph\" style:class=\"text\">\
         <style:paragraph-properties fo:margin-top=\"0pt\" fo:margin-bottom=\"0pt\"/></style:style>\
         <style:style style:name=\"Footnote\" style:family=\"paragraph\" style:parent-style-name=\"Standard\">\
         <style:text-properties fo:font-size=\"9pt\" style:font-size-asian=\"9pt\"/></style:style>\
         <style:style style:name=\"Graphics\" style:family=\"graphic\"/>",
    );
    let h_sizes = [16.0, 14.0, 12.0, 11.0, 10.5, 10.0];
    for (idx, sz) in h_sizes.iter().enumerate() {
        let n = idx + 1;
        named_styles.push_str(&format!(
            "<style:style style:name=\"Heading_20_{n}\" style:display-name=\"Heading {n}\" \
             style:family=\"paragraph\" style:parent-style-name=\"Standard\" style:default-outline-level=\"{n}\">\
             <style:text-properties fo:font-size=\"{sz:.1}pt\" style:font-size-asian=\"{sz:.1}pt\" \
             fo:font-weight=\"bold\" style:font-weight-asian=\"bold\"/></style:style>"
        ));
    }

    let mut bullet_lvls = String::new();
    let mut num_lvls = String::new();
    for lvl in 1..=7 {
        let indent = 6.35 * f64::from(lvl);
        bullet_lvls.push_str(&format!(
            "<text:list-level-style-bullet text:level=\"{lvl}\" text:bullet-char=\"•\">\
             <style:list-level-properties text:space-before=\"{indent:.2}mm\" text:min-label-width=\"5mm\"/>\
             </text:list-level-style-bullet>"
        ));
        num_lvls.push_str(&format!(
            "<text:list-level-style-number text:level=\"{lvl}\" style:num-suffix=\".\" style:num-format=\"1\">\
             <style:list-level-properties text:space-before=\"{indent:.2}mm\" text:min-label-width=\"5mm\"/>\
             </text:list-level-style-number>"
        ));
    }

    let has_header = !header_xml.is_empty();
    let has_footer = !footer_xml.is_empty();
    let odt_margin_top_mm = if has_header {
        pd.margins.top.to_mm()
    } else {
        (pd.margins.top + pd.header_margin).to_mm()
    };
    let odt_margin_bottom_mm = if has_footer {
        pd.margins.bottom.to_mm()
    } else {
        (pd.margins.bottom + pd.footer_margin).to_mm()
    };
    let header_style_xml = if has_header {
        format!(
            "<style:header-style><style:header-footer-properties fo:min-height=\"{:.2}mm\" fo:margin-bottom=\"0mm\"/></style:header-style>",
            pd.header_margin.to_mm().max(0.0)
        )
    } else {
        String::new()
    };
    let footer_style_xml = if has_footer {
        format!(
            "<style:footer-style><style:header-footer-properties fo:min-height=\"{:.2}mm\" fo:margin-top=\"0mm\"/></style:footer-style>",
            pd.footer_margin.to_mm().max(0.0)
        )
    } else {
        String::new()
    };

    let styles_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <office:document-styles \
         xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
         xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" \
         xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" \
         xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" \
         xmlns:svg=\"urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0\" \
         office:version=\"1.2\">\
         {font_decls}\
         <office:styles>{named_styles}\
         <text:list-style style:name=\"L_bullet\">{bullet_lvls}</text:list-style>\
         <text:list-style style:name=\"L_number\">{num_lvls}</text:list-style>\
         </office:styles>\
         <office:automatic-styles>\
         <style:page-layout style:name=\"pm1\">\
         <style:page-layout-properties fo:page-width=\"{:.2}mm\" fo:page-height=\"{:.2}mm\" \
         style:print-orientation=\"{orient}\" fo:margin-top=\"{:.2}mm\" fo:margin-bottom=\"{:.2}mm\" \
         fo:margin-left=\"{:.2}mm\" fo:margin-right=\"{:.2}mm\"/>\
         {header_style_xml}{footer_style_xml}\
         </style:page-layout>\
         </office:automatic-styles>\
         <office:master-styles>\
         <style:master-page style:name=\"Standard\" style:page-layout-name=\"pm1\">{header_xml}{footer_xml}</style:master-page>\
         </office:master-styles>\
         </office:document-styles>\n",
        pd.effective_width().to_mm(),
        pd.effective_height().to_mm(),
        odt_margin_top_mm,
        odt_margin_bottom_mm,
        pd.margins.left.to_mm(),
        pd.margins.right.to_mm(),
    );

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
    let meta_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <office:document-meta \
         xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
         xmlns:meta=\"urn:oasis:names:tc:opendocument:xmlns:meta:1.0\" \
         xmlns:dc=\"http://purl.org/dc/elements/1.1/\" office:version=\"1.2\">\
         <office:meta>\
         <meta:generator>hwp2x/0.3.0</meta:generator>\
         <dc:title>{}</dc:title><dc:subject>{}</dc:subject>\
         <dc:creator>{}</dc:creator><meta:initial-creator>{}</meta:initial-creator>\
         <meta:keyword>{}</meta:keyword>\
         <meta:creation-date>{}</meta:creation-date><dc:date>{}</dc:date>\
         </office:meta></office:document-meta>\n",
        xml_escape(&doc.summary.title),
        xml_escape(&doc.summary.subject),
        xml_escape(&doc.summary.author),
        xml_escape(&doc.summary.author),
        xml_escape(&doc.summary.keywords),
        xml_escape(created),
        xml_escape(modified),
    );

    let mut manifest_xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <manifest:manifest xmlns:manifest=\"urn:oasis:names:tc:opendocument:xmlns:manifest:1.0\" manifest:version=\"1.2\">\
         <manifest:file-entry manifest:full-path=\"/\" manifest:version=\"1.2\" manifest:media-type=\"{ODT_MIMETYPE}\"/>\
         <manifest:file-entry manifest:full-path=\"meta.xml\" manifest:media-type=\"text/xml\"/>\
         <manifest:file-entry manifest:full-path=\"styles.xml\" manifest:media-type=\"text/xml\"/>\
         <manifest:file-entry manifest:full-path=\"content.xml\" manifest:media-type=\"text/xml\"/>"
    );
    for (path, mime, _) in state.pictures.values() {
        manifest_xml.push_str(&format!(
            "<manifest:file-entry manifest:full-path=\"{}\" manifest:media-type=\"{}\"/>",
            xml_escape(path),
            xml_escape(mime)
        ));
    }
    manifest_xml.push_str("</manifest:manifest>\n");

    let mut zip = DeterministicZipWriter::new();

    // 1. mimetype MUST be first entry, Stored uncompressed
    zip.write_stored("mimetype", ODT_MIMETYPE.as_bytes())?;

    // 2. META-INF/manifest.xml
    zip.write_deflated("META-INF/manifest.xml", manifest_xml.as_bytes())?;

    // 3. meta.xml, styles.xml, content.xml
    zip.write_deflated("meta.xml", meta_xml.as_bytes())?;

    zip.write_deflated("styles.xml", styles_xml.as_bytes())?;

    zip.write_deflated("content.xml", content_xml.as_bytes())?;

    // 4. Embedded pictures
    for (path, _, data) in state.pictures.values() {
        zip.write_deflated(path, data)?;
    }

    zip.finish()
}
