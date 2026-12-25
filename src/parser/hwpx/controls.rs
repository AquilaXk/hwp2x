//! HWPX (KS X 6101 / OWPML) section properties (`hp:secPr`), column definitions (`hp:colPr`),
//! headers/footers, fields (`hp:fieldBegin`..`hp:fieldEnd`), and inline controls parser.

use crate::model::{
    ApplyPageTarget, AutoNum, AutoNumKind, BookmarkControl, CaptionSide, CharOverlap,
    CharOverlapBorder, ColDef, ColumnDef, ColumnDirection, ColumnType, CommonObjAttr, DropCapStyle,
    EndnotePlacement, EndnoteShape, FieldControl, FootnotePlacement, FootnoteShape, HorzObjAlign,
    HorzRelTo, IndexMarkControl, LineNumberRestart, LineNumberShape, MasterPageTarget, MemoEntry,
    NewNum, NoteNumberingRule, NumberFormat, ObjNumberingType, PageBinding, PageBorderBasis,
    PageBorderFill, PageDef, PageFillArea, PageHidingFlags, PageNumCtrl, PageNumPos,
    PageNumPosition, Paragraph, ParameterItem, ParameterList, ParameterValue, RichFieldControl,
    RichFieldKind, RubyAlign, RubyPosition, RubyText, Section, SectionDef, SeparatorLength,
    SizeRelTo, TextFlowSide, TextWrapMode, TitleMark, TrackChangeMarker, TrackChangeMarkerKind,
    VertObjAlign, VertRelTo, VerticalAlign, VerticalTextMode,
};
use crate::parser::hwpx::header::{
    attr_bool, attr_i32, attr_str, attr_u16, attr_u32, parse_color_opt, parse_xml_rich_border,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use quick_xml::events::BytesStart;

// ── Common Object Attribute Parsers ─────────────────────────────────────────

pub(crate) fn parse_common_obj_start(e: &BytesStart<'_>) -> CommonObjAttr {
    let mut c = CommonObjAttr::default();
    if let Some(z) = attr_i32(e, "zOrder") {
        c.z_order = z;
    }
    c.text_wrap = parse_text_wrap(attr_str(e, "textWrap").as_deref());
    c.text_flow = parse_text_flow(attr_str(e, "textFlow").as_deref());
    c.numbering_type = parse_numbering_type(attr_str(e, "numberingType").as_deref());
    c.dropcap_style = parse_dropcap_style(attr_str(e, "dropcapstyle").as_deref());
    if let Some(inst) = attr_u32(e, "instid") {
        c.instance_id = inst;
    }
    if let Some(w) = attr_i32(e, "width") {
        c.width = HwpUnit::new(w);
    }
    if let Some(h) = attr_i32(e, "height") {
        c.height = HwpUnit::new(h);
    }
    if let Some(desc) = attr_str(e, "desc")
        .or_else(|| attr_str(e, "alt"))
        .filter(|s| !s.is_empty())
    {
        c.description = Some(desc);
    }
    c.raw_attr = c.encode_hwp5_attr();
    c
}

pub(crate) fn apply_common_obj_child(
    name: &str,
    e: &BytesStart<'_>,
    c: &mut CommonObjAttr,
) -> bool {
    match name {
        "sz" => {
            if let Some(w) = attr_i32(e, "width") {
                c.width = HwpUnit::new(w);
            }
            if let Some(h) = attr_i32(e, "height") {
                c.height = HwpUnit::new(h);
            }
            if let Some(wr) = attr_str(e, "widthRelTo") {
                c.width_rel_to = parse_size_rel_to(&wr);
            }
            if let Some(hr) = attr_str(e, "heightRelTo") {
                c.height_rel_to = parse_size_rel_to(&hr);
            }
            c.raw_attr = c.encode_hwp5_attr();
            true
        }
        "pos" => {
            if let Some(v) = attr_bool(e, "treatAsChar") {
                c.treat_as_char = v;
            }
            if let Some(v) = attr_bool(e, "affectLSpacing") {
                c.affect_line_spacing = v;
            }
            if let Some(v) = attr_bool(e, "flowWithText") {
                c.flow_with_text = v;
            }
            if let Some(v) = attr_bool(e, "allowOverlap") {
                c.allow_overlap = v;
            }
            if let Some(vr) = attr_str(e, "vertRelTo") {
                c.vert_rel_to = parse_vert_rel_to(&vr);
            }
            if let Some(hr) = attr_str(e, "horzRelTo") {
                c.horz_rel_to = parse_horz_rel_to(&hr);
            }
            if let Some(va) = attr_str(e, "vertAlign") {
                c.vert_align = parse_vert_obj_align(&va);
            }
            if let Some(ha) = attr_str(e, "horzAlign") {
                c.horz_align = parse_horz_obj_align(&ha);
            }
            if let Some(vo) = attr_i32(e, "vertOffset") {
                c.vert_offset = HwpUnit::new(vo);
            }
            if let Some(ho) = attr_i32(e, "horzOffset") {
                c.horz_offset = HwpUnit::new(ho);
            }
            c.raw_attr = c.encode_hwp5_attr();
            true
        }
        "outMargin" => {
            c.out_margin = Margins {
                left: HwpUnit::new(attr_i32(e, "left").unwrap_or(0)),
                right: HwpUnit::new(attr_i32(e, "right").unwrap_or(0)),
                top: HwpUnit::new(attr_i32(e, "top").unwrap_or(0)),
                bottom: HwpUnit::new(attr_i32(e, "bottom").unwrap_or(0)),
            };
            true
        }
        "shapeComment" => true,
        _ => false,
    }
}

pub(crate) fn parse_text_wrap(raw: Option<&str>) -> TextWrapMode {
    match raw
        .unwrap_or("TOP_AND_BOTTOM")
        .to_ascii_uppercase()
        .as_str()
    {
        "SQUARE" => TextWrapMode::Square,
        "TIGHT" => TextWrapMode::Tight,
        "THROUGH" => TextWrapMode::Through,
        "BEHIND_TEXT" => TextWrapMode::BehindText,
        "IN_FRONT_OF_TEXT" => TextWrapMode::InFrontOfText,
        _ => TextWrapMode::TopAndBottom,
    }
}

pub(crate) fn parse_text_flow(raw: Option<&str>) -> TextFlowSide {
    match raw.unwrap_or("BOTH_SIDES").to_ascii_uppercase().as_str() {
        "LEFT_ONLY" => TextFlowSide::LeftOnly,
        "RIGHT_ONLY" => TextFlowSide::RightOnly,
        "LARGEST_ONLY" => TextFlowSide::LargestOnly,
        _ => TextFlowSide::BothSides,
    }
}

pub(crate) fn parse_vert_rel_to(s: &str) -> VertRelTo {
    match s.trim().to_ascii_uppercase().as_str() {
        "PAPER" => VertRelTo::Paper,
        "PAGE" => VertRelTo::Page,
        "LINE" => VertRelTo::Line,
        _ => VertRelTo::Para,
    }
}

pub(crate) fn parse_horz_rel_to(s: &str) -> HorzRelTo {
    match s.trim().to_ascii_uppercase().as_str() {
        "PAPER" => HorzRelTo::Paper,
        "PAGE" => HorzRelTo::Page,
        "PARA" => HorzRelTo::Para,
        "CHAR" => HorzRelTo::Char,
        _ => HorzRelTo::Column,
    }
}

pub(crate) fn parse_vert_obj_align(s: &str) -> VertObjAlign {
    match s.trim().to_ascii_uppercase().as_str() {
        "CENTER" => VertObjAlign::Center,
        "BOTTOM" => VertObjAlign::Bottom,
        "INSIDE" => VertObjAlign::Inside,
        "OUTSIDE" => VertObjAlign::Outside,
        _ => VertObjAlign::Top,
    }
}

pub(crate) fn parse_horz_obj_align(s: &str) -> HorzObjAlign {
    match s.trim().to_ascii_uppercase().as_str() {
        "CENTER" => HorzObjAlign::Center,
        "RIGHT" => HorzObjAlign::Right,
        "INSIDE" => HorzObjAlign::Inside,
        "OUTSIDE" => HorzObjAlign::Outside,
        _ => HorzObjAlign::Left,
    }
}

pub(crate) fn parse_size_rel_to(s: &str) -> SizeRelTo {
    match s.trim().to_ascii_uppercase().as_str() {
        "PAPER" => SizeRelTo::Paper,
        "PAGE" => SizeRelTo::Page,
        "COLUMN" => SizeRelTo::Column,
        "PARA" => SizeRelTo::Para,
        _ => SizeRelTo::Absolute,
    }
}

pub(crate) fn parse_numbering_type(raw: Option<&str>) -> ObjNumberingType {
    match raw.unwrap_or("NONE").to_ascii_uppercase().as_str() {
        "PICTURE" => ObjNumberingType::Picture,
        "TABLE" => ObjNumberingType::Table,
        "EQUATION" => ObjNumberingType::Equation,
        _ => ObjNumberingType::None,
    }
}

pub(crate) fn parse_dropcap_style(raw: Option<&str>) -> DropCapStyle {
    match raw.unwrap_or("NONE").to_ascii_uppercase().as_str() {
        "DOUBLE_LINE" => DropCapStyle::DoubleLine,
        "TRIPLE_LINE" => DropCapStyle::TripleLine,
        "MARGIN" => DropCapStyle::Margin,
        _ => DropCapStyle::None,
    }
}

pub(crate) fn parse_caption_side(raw: Option<&str>) -> CaptionSide {
    match raw.unwrap_or("BOTTOM").to_ascii_uppercase().as_str() {
        "LEFT" => CaptionSide::Left,
        "RIGHT" => CaptionSide::Right,
        "TOP" => CaptionSide::Top,
        _ => CaptionSide::Bottom,
    }
}

pub(crate) fn parse_vert_align(raw: Option<&str>) -> VerticalAlign {
    match raw.unwrap_or("CENTER").to_ascii_uppercase().as_str() {
        "TOP" => VerticalAlign::Top,
        "BOTTOM" => VerticalAlign::Bottom,
        _ => VerticalAlign::Center,
    }
}

pub(crate) fn parse_apply_target(raw: Option<&str>) -> ApplyPageTarget {
    match raw.unwrap_or("BOTH").to_ascii_uppercase().as_str() {
        "EVEN" => ApplyPageTarget::Even,
        "ODD" => ApplyPageTarget::Odd,
        _ => ApplyPageTarget::Both,
    }
}

pub(crate) fn parse_master_page_target(raw: Option<&str>, page_number: u32) -> MasterPageTarget {
    match raw.unwrap_or("BOTH").to_ascii_uppercase().as_str() {
        "EVEN" => MasterPageTarget::Even,
        "ODD" => MasterPageTarget::Odd,
        "LAST_PAGE" => MasterPageTarget::LastPage,
        "OPTIONAL_PAGE" => MasterPageTarget::OptionalPage(page_number.max(1)),
        _ => MasterPageTarget::Both,
    }
}

// ── Section Properties (`hp:secPr`) ─────────────────────────────────────────

pub(crate) fn apply_sec_pr_attrs(
    e: &BytesStart<'_>,
    section: &mut Section,
    sec_def: &mut SectionDef,
) {
    if let Some(dir) = attr_str(e, "textDirection") {
        let mode = match dir.to_ascii_uppercase().as_str() {
            "VERTICAL" | "VERTICAL_ROTATE" => VerticalTextMode::VerticalRotateLatin,
            "VERTICAL_UPRIGHT" => VerticalTextMode::VerticalUprightLatin,
            _ => VerticalTextMode::Horizontal,
        };
        section.vertical_mode = mode;
        sec_def.text_direction = mode;
        sec_def.set_flag(
            SectionDef::FLAG_TEXT_DIRECTION_VERTICAL,
            !matches!(mode, VerticalTextMode::Horizontal),
        );
    }
    if let Some(sc) = attr_i32(e, "spaceColumns") {
        sec_def.column_spacing = HwpUnit::new(sc);
    }
    if let Some(ts) = attr_i32(e, "tabStopVal").or_else(|| attr_i32(e, "tabStop")) {
        sec_def.default_tab_spacing = HwpUnit::new(ts);
    }
    if let Some(ol) = attr_u16(e, "outlineShapeIDRef") {
        sec_def.outline_numbering_id = ol;
    }
    if let Some(ms) = attr_u16(e, "memoShapeIDRef") {
        sec_def.memo_shape_id = ms;
    }
}

pub(crate) fn apply_sec_grid(e: &BytesStart<'_>, sec_def: &mut SectionDef) {
    if let Some(lg) = attr_i32(e, "lineGrid") {
        sec_def.line_grid = HwpUnit::new(lg);
    }
    if let Some(cg) = attr_i32(e, "charGrid") {
        sec_def.char_grid = HwpUnit::new(cg);
    }
}

pub(crate) fn apply_sec_start_num(e: &BytesStart<'_>, sec_def: &mut SectionDef) {
    if let Some(v) = attr_u16(e, "page") {
        sec_def.start_numbers.page = v;
    }
    if let Some(v) = attr_u16(e, "pic") {
        sec_def.start_numbers.picture = v;
    }
    if let Some(v) = attr_u16(e, "tbl") {
        sec_def.start_numbers.table = v;
    }
    if let Some(v) = attr_u16(e, "equation") {
        sec_def.start_numbers.equation = v;
    }
    if let Some(starts_on) = attr_str(e, "pageStartsOn") {
        let non_both = !starts_on.eq_ignore_ascii_case("BOTH");
        sec_def.set_flag(SectionDef::FLAG_PAGE_STARTS_ON, non_both);
    }
}

pub(crate) fn apply_sec_visibility(e: &BytesStart<'_>, sec_def: &mut SectionDef) {
    let hide_header = attr_bool(e, "hideFirstHeader").unwrap_or(false);
    let hide_footer = attr_bool(e, "hideFirstFooter").unwrap_or(false);
    let hide_master = attr_bool(e, "hideFirstMasterPage").unwrap_or(false);
    let hide_page_num = attr_bool(e, "hideFirstPageNum").unwrap_or(false);
    let hide_empty_line = attr_bool(e, "hideFirstEmptyLine").unwrap_or(false);
    let hide_border = attr_str(e, "border")
        .map(|s| s.eq_ignore_ascii_case("HIDE_FIRST") || s.eq_ignore_ascii_case("HIDE_ALL"))
        .unwrap_or(false);
    let hide_fill = attr_str(e, "fill")
        .map(|s| s.eq_ignore_ascii_case("HIDE_FIRST") || s.eq_ignore_ascii_case("HIDE_ALL"))
        .unwrap_or(false);

    sec_def.page_hiding = PageHidingFlags {
        hide_header,
        hide_footer,
        hide_master_page: hide_master,
        hide_border,
        hide_fill,
        hide_page_num,
    };
    sec_def.set_flag(SectionDef::FLAG_HIDE_HEADER, hide_header);
    sec_def.set_flag(SectionDef::FLAG_HIDE_FOOTER, hide_footer);
    sec_def.set_flag(SectionDef::FLAG_HIDE_MASTER_PAGE, hide_master);
    sec_def.set_flag(SectionDef::FLAG_HIDE_BORDER, hide_border);
    sec_def.set_flag(SectionDef::FLAG_HIDE_FILL, hide_fill);
    sec_def.set_flag(SectionDef::FLAG_HIDE_PAGE_NUM, hide_page_num);
    sec_def.set_flag(SectionDef::FLAG_HIDE_EMPTY_LINE, hide_empty_line);
}

pub(crate) fn apply_line_number_shape(e: &BytesStart<'_>, sec_def: &mut SectionDef) {
    let restart_type = attr_str(e, "restartType")
        .map(|s| match s.trim().to_ascii_uppercase().as_str() {
            "1" | "PAGE" | "RESTART_PAGE" => LineNumberRestart::RestartPage,
            "2" | "SECTION" | "RESTART_SECTION" => LineNumberRestart::RestartSection,
            "3" | "CONTINUOUS" => LineNumberRestart::Continuous,
            _ => LineNumberRestart::None,
        })
        .unwrap_or(LineNumberRestart::None);
    let count_by = attr_u32(e, "countBy").unwrap_or(0);
    let distance = HwpUnit::new(attr_i32(e, "distance").unwrap_or(0));
    let start_number = attr_u32(e, "startNumber").unwrap_or(0);
    if !matches!(restart_type, LineNumberRestart::None) || count_by > 0 || start_number > 0 {
        sec_def.line_number_shape = Some(LineNumberShape {
            restart_type,
            count_by,
            distance,
            start_number,
        });
    }
}

pub(crate) fn apply_page_pr(e: &BytesStart<'_>, section: &mut Section, sec_def: &mut SectionDef) {
    let width = attr_i32(e, "width").unwrap_or(59528);
    let height = attr_i32(e, "height").unwrap_or(84188);
    // OWPML / KS X 6101 inverted landscape naming:
    // WIDELY = Portrait (landscape=false), NARROWLY = Landscape (landscape=true).
    let landscape = attr_str(e, "landscape")
        .map(|s| PageDef::landscape_from_hwpx_str(&s))
        .unwrap_or(false);
    let binding = attr_str(e, "gutterType")
        .map(|s| match s.trim().to_ascii_uppercase().as_str() {
            "LEFT_RIGHT" => PageBinding::DuplexSided,
            "TOP_BOTTOM" => PageBinding::TopFlip,
            _ => PageBinding::SingleSided,
        })
        .unwrap_or(PageBinding::SingleSided);

    section.page_def = PageDef {
        width: HwpUnit::new(width),
        height: HwpUnit::new(height),
        landscape,
        ..section.page_def
    };
    sec_def.page_def.page = section.page_def;
    sec_def.page_def.binding = binding;
    sec_def.page_def.raw_attr = u32::from(landscape) | (u32::from(binding.to_hwp5()) << 1);
}

pub(crate) fn apply_page_margin(
    e: &BytesStart<'_>,
    section: &mut Section,
    sec_def: &mut SectionDef,
) {
    section.page_def.margins = Margins {
        left: HwpUnit::new(attr_i32(e, "left").unwrap_or(8504)),
        right: HwpUnit::new(attr_i32(e, "right").unwrap_or(8504)),
        top: HwpUnit::new(attr_i32(e, "top").unwrap_or(5668)),
        bottom: HwpUnit::new(attr_i32(e, "bottom").unwrap_or(4252)),
    };
    section.page_def.header_margin = HwpUnit::new(attr_i32(e, "header").unwrap_or(4252));
    section.page_def.footer_margin = HwpUnit::new(attr_i32(e, "footer").unwrap_or(4252));
    section.page_def.gutter = HwpUnit::new(attr_i32(e, "gutter").unwrap_or(0));
    sec_def.page_def.page = section.page_def;
}

/// Incremental builder for `<hp:footNotePr>` or `<hp:endNotePr>`.
#[derive(Debug)]
pub(crate) struct NotePrBuilder {
    pub(crate) is_endnote: bool,
    pub(crate) footnote: FootnoteShape,
    pub(crate) endnote: EndnoteShape,
}

impl NotePrBuilder {
    pub(crate) fn new(is_endnote: bool) -> Self {
        Self {
            is_endnote,
            footnote: FootnoteShape::default(),
            endnote: EndnoteShape::default(),
        }
    }

    pub(crate) fn handle_element(&mut self, name: &str, e: &BytesStart<'_>) {
        match name {
            "autoNumFormat" => {
                let nf = attr_str(e, "type")
                    .map(|s| NumberFormat::from_hwpx_str(&s))
                    .unwrap_or(NumberFormat::Digit);
                let user_char = attr_str(e, "userChar")
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\0');
                let prefix_char = attr_str(e, "prefixChar")
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\0');
                let suffix_char = attr_str(e, "suffixChar")
                    .and_then(|s| s.chars().next())
                    .unwrap_or('\0');
                let superscript = attr_bool(e, "supscript").unwrap_or(false);
                if self.is_endnote {
                    self.endnote.number_format = nf;
                    self.endnote.user_char = user_char;
                    self.endnote.prefix_char = prefix_char;
                    self.endnote.suffix_char = suffix_char;
                    self.endnote.superscript = superscript;
                } else {
                    self.footnote.number_format = nf;
                    self.footnote.user_char = user_char;
                    self.footnote.prefix_char = prefix_char;
                    self.footnote.suffix_char = suffix_char;
                    self.footnote.superscript = superscript;
                }
            }
            "noteLine" => {
                let len = attr_i32(e, "length")
                    .map(SeparatorLength::from_hwp5_i32)
                    .unwrap_or(SeparatorLength::OneThirdColumn);
                let edge = parse_xml_rich_border(e);
                if self.is_endnote {
                    self.endnote.separator_length = len;
                    self.endnote.separator_line = edge;
                } else {
                    self.footnote.separator_length = len;
                    self.footnote.separator_line = edge;
                }
            }
            "noteSpacing" => {
                let between = HwpUnit::new(attr_i32(e, "betweenNotes").unwrap_or(283));
                let below = HwpUnit::new(attr_i32(e, "belowLine").unwrap_or(567));
                let above = HwpUnit::new(attr_i32(e, "aboveLine").unwrap_or(850));
                if self.is_endnote {
                    self.endnote.note_spacing = between;
                    self.endnote.separator_margin_bottom = below;
                    self.endnote.separator_margin_top = above;
                } else {
                    self.footnote.note_spacing = between;
                    self.footnote.separator_margin_bottom = below;
                    self.footnote.separator_margin_top = above;
                }
            }
            "numbering" => {
                let rule = attr_str(e, "type")
                    .map(|s| match s.trim().to_ascii_uppercase().as_str() {
                        "ON_SECTION" => NoteNumberingRule::RestartSection,
                        "ON_PAGE" => NoteNumberingRule::RestartPage,
                        _ => NoteNumberingRule::Continue,
                    })
                    .unwrap_or(NoteNumberingRule::Continue);
                let start = attr_u16(e, "newNum").unwrap_or(1);
                if self.is_endnote {
                    self.endnote.numbering = rule;
                    self.endnote.start_number = start;
                } else {
                    self.footnote.numbering = rule;
                    self.footnote.start_number = start;
                }
            }
            "placement" => {
                let beneath = attr_bool(e, "beneathText").unwrap_or(false);
                let place_str = attr_str(e, "place")
                    .unwrap_or_default()
                    .to_ascii_uppercase();
                if self.is_endnote {
                    self.endnote.beneath_text = beneath;
                    self.endnote.placement = match place_str.as_str() {
                        "END_OF_SECTION" => EndnotePlacement::EndOfSection,
                        _ => EndnotePlacement::EndOfDocument,
                    };
                } else {
                    self.footnote.beneath_text = beneath;
                    self.footnote.placement = match place_str.as_str() {
                        "MERGED_COLUMN" => FootnotePlacement::MergedColumn,
                        "RIGHT_MOST_COLUMN" => FootnotePlacement::RightMostColumn,
                        _ => FootnotePlacement::EachColumn,
                    };
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn parse_page_border_fill_start(e: &BytesStart<'_>) -> PageBorderFill {
    let apply_to = parse_apply_target(attr_str(e, "type").as_deref());
    let border_fill_id = attr_u16(e, "borderFillIDRef").unwrap_or(0);
    let basis = attr_str(e, "textBorder")
        .map(|s| {
            if s.eq_ignore_ascii_case("PAPER") {
                PageBorderBasis::PaperBased
            } else {
                PageBorderBasis::BodyBased
            }
        })
        .unwrap_or(PageBorderBasis::BodyBased);
    let header_inside = attr_bool(e, "headerInside").unwrap_or(false);
    let footer_inside = attr_bool(e, "footerInside").unwrap_or(false);
    let fill_area = attr_str(e, "fillArea")
        .map(|s| match s.trim().to_ascii_uppercase().as_str() {
            "PAGE" => PageFillArea::Page,
            "CONTENT" => PageFillArea::Content,
            _ => PageFillArea::Paper,
        })
        .unwrap_or(PageFillArea::Paper);
    PageBorderFill {
        apply_to,
        basis,
        fill_area,
        border_fill_id,
        offsets: Margins::default(),
        header_inside,
        footer_inside,
        text_border: matches!(basis, PageBorderBasis::BodyBased),
        raw_attr: 0,
    }
}

pub(crate) fn apply_page_border_offset(e: &BytesStart<'_>, pbf: &mut PageBorderFill) {
    pbf.offsets = Margins {
        left: HwpUnit::new(attr_i32(e, "left").unwrap_or(0)),
        right: HwpUnit::new(attr_i32(e, "right").unwrap_or(0)),
        top: HwpUnit::new(attr_i32(e, "top").unwrap_or(0)),
        bottom: HwpUnit::new(attr_i32(e, "bottom").unwrap_or(0)),
    };
}

// ── Column Definition (`hp:colPr`) ──────────────────────────────────────────

pub(crate) fn parse_col_pr_start(e: &BytesStart<'_>) -> ColDef {
    let column_type = attr_str(e, "type")
        .map(|s| ColumnType::from_hwpx_str(&s))
        .unwrap_or(ColumnType::Newspaper);
    let count = attr_u16(e, "colCount").unwrap_or(1).max(1);
    let direction = attr_str(e, "layout")
        .map(|s| match s.trim().to_ascii_uppercase().as_str() {
            "RIGHT" | "RIGHT_TO_LEFT" => ColumnDirection::RightToLeft,
            "MIRROR" => ColumnDirection::Mirror,
            _ => ColumnDirection::LeftToRight,
        })
        .unwrap_or(ColumnDirection::LeftToRight);
    let same_width = attr_bool(e, "sameSz").unwrap_or(true);
    let gap = HwpUnit::new(attr_i32(e, "sameGap").unwrap_or(2268));
    let mut col_def = ColDef {
        column_type,
        count,
        direction,
        same_width,
        gap,
        ..ColDef::default()
    };
    if let Some(cl) = attr_str(e, "colLine").or_else(|| attr_str(e, "separatorLine")) {
        let style = crate::model::BorderLineStyle::from_hwpx_str(&cl);
        if !matches!(style, crate::model::BorderLineStyle::None)
            || cl == "1"
            || cl.eq_ignore_ascii_case("true")
        {
            col_def.separator_line.style = if matches!(style, crate::model::BorderLineStyle::None) {
                crate::model::BorderLineStyle::Solid
            } else {
                style
            };
        }
    }
    col_def
}

pub(crate) fn apply_col_pr_child(name: &str, e: &BytesStart<'_>, col: &mut ColDef) {
    match name {
        "colSz" => {
            if let Some(w) = attr_i32(e, "width") {
                col.widths.push(HwpUnit::new(w));
            }
            if let Some(g) = attr_i32(e, "gap") {
                col.gaps.push(HwpUnit::new(g));
            }
        }
        "colLine" => {
            col.separator_line = parse_xml_rich_border(e);
        }
        _ => {}
    }
}

pub(crate) fn col_def_to_legacy(col: &ColDef) -> ColumnDef {
    col.to_legacy()
}

// ── Fields (`hp:fieldBegin` .. `hp:fieldEnd`) ───────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct ActiveFieldState {
    pub(crate) begin_id: u32,
    pub(crate) start_pos: u32,
    pub(crate) rich: RichFieldControl,
    pub(crate) cur_param_name: Option<String>,
    pub(crate) cur_param_kind: Option<ParamTagKind>,
    pub(crate) cur_param_buf: String,
    pub(crate) in_begin_element: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParamTagKind {
    String,
    Integer,
    UnsignedInt,
    Boolean,
}

impl ActiveFieldState {
    pub(crate) fn from_start(e: &BytesStart<'_>, start_pos: u32) -> Self {
        let begin_id = attr_u32(e, "id").unwrap_or(0);
        let field_id = attr_u32(e, "fieldid").unwrap_or(0);
        let kind_str = attr_str(e, "type").unwrap_or_default();
        let kind = RichFieldKind::from_hwpx_type(&kind_str);
        let ctrl_id = kind.to_ctrl_id();
        let name = attr_str(e, "name").unwrap_or_default();
        let editable = attr_bool(e, "editable").unwrap_or(true);
        let dirty = attr_bool(e, "dirty").unwrap_or(false);
        let rich = RichFieldControl {
            kind,
            name: name.clone(),
            command: name,
            instruction: String::new(),
            text: String::new(),
            properties: 0,
            extra_properties: 0,
            field_id,
            ctrl_id,
            instance_id: begin_id,
            memo_index: 0,
            editable,
            dirty,
            guide_residue: false,
            parameters: ParameterList::default(),
            memo_paragraphs: Vec::new(),
            raw_parameters_xml: None,
        };
        Self {
            begin_id,
            start_pos,
            rich,
            cur_param_name: None,
            cur_param_kind: None,
            cur_param_buf: String::new(),
            in_begin_element: true,
        }
    }

    pub(crate) fn start_param(&mut self, tag: &str, e: &BytesStart<'_>) -> bool {
        let kind = match tag {
            "stringParam" => ParamTagKind::String,
            "integerParam" => ParamTagKind::Integer,
            "unsignedIntParam" => ParamTagKind::UnsignedInt,
            "booleanParam" => ParamTagKind::Boolean,
            _ => return false,
        };
        self.cur_param_kind = Some(kind);
        self.cur_param_name = attr_str(e, "name");
        self.cur_param_buf.clear();
        true
    }

    pub(crate) fn push_param_text(&mut self, txt: &str) {
        if self.cur_param_kind.is_some() {
            self.cur_param_buf.push_str(txt);
        }
    }

    pub(crate) fn finish_param(&mut self) {
        let Some(kind) = self.cur_param_kind.take() else {
            return;
        };
        let param_name = self.cur_param_name.take();
        let raw_val = std::mem::take(&mut self.cur_param_buf);
        let value = match kind {
            ParamTagKind::String => ParameterValue::BStr(raw_val.clone()),
            ParamTagKind::Integer => ParameterValue::Int32(raw_val.trim().parse().unwrap_or(0)),
            ParamTagKind::UnsignedInt => {
                ParameterValue::UInt32(raw_val.trim().parse().unwrap_or(0))
            }
            ParamTagKind::Boolean => ParameterValue::Bool(
                raw_val.trim() == "1" || raw_val.trim().eq_ignore_ascii_case("true"),
            ),
        };
        let item_id = self.rich.parameters.items.len() as u16;
        self.rich.parameters.items.push(ParameterItem {
            item_id,
            name: param_name.clone(),
            value,
        });

        if let Some(ref pname) = param_name {
            match pname.as_str() {
                "Command" => {
                    self.rich.command = raw_val.clone();
                    if let Some(dir) = extract_clickhere_direction(&raw_val)
                        && self.rich.instruction.is_empty()
                    {
                        self.rich.instruction = dir;
                    }
                }
                "Direction" => {
                    if !raw_val.is_empty() {
                        self.rich.instruction = raw_val;
                    }
                }
                "Prop" => {
                    if let Ok(p) = raw_val.trim().parse::<u32>() {
                        self.rich.properties = p;
                    }
                }
                "Path" => {
                    if self.rich.command.is_empty() {
                        self.rich.command = raw_val;
                    }
                }
                "MemoShapeID" | "MemoIndex" => {
                    if let Ok(m) = raw_val.trim().parse::<u32>() {
                        self.rich.memo_index = m;
                    }
                }
                _ => {}
            }
        }
    }

    pub(crate) fn to_legacy(&self) -> FieldControl {
        self.rich.to_legacy()
    }

    pub(crate) fn to_memo_entry(&self) -> Option<MemoEntry> {
        if !matches!(self.rich.kind, RichFieldKind::Memo) {
            return None;
        }
        let author = self
            .rich
            .parameters
            .get_str("Author")
            .unwrap_or_default()
            .to_string();
        let timestamp = self
            .rich
            .parameters
            .get_str("CreateDateTime")
            .or_else(|| self.rich.parameters.get_str("Date"))
            .unwrap_or_default()
            .to_string();
        let memo_shape_id = self.rich.memo_index.min(u32::from(u16::MAX)) as u16;
        Some(MemoEntry {
            memo_shape_id,
            author,
            timestamp,
            number: self.rich.field_id,
            paragraphs: self.rich.memo_paragraphs.clone(),
            raw_data: None,
        })
    }
}

/// Extract ClickHere direction/instruction from either `Clickhere:set:...:Direction:wstring:N:<text>`
/// or plain `;`-delimited Hancom ClickHere command strings (`<direction>;<help>`).
pub(crate) fn extract_clickhere_direction(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(idx) = trimmed.find("Direction:wstring:") {
        let after = &trimmed[idx + "Direction:wstring:".len()..];
        if let Some((len_str, rest)) = after.split_once(':')
            && let Ok(char_len) = len_str.trim().parse::<usize>()
        {
            let extracted: String = rest.chars().take(char_len).collect();
            if !extracted.is_empty() {
                return Some(extracted);
            }
        }
    }
    // Plain `;`-delimited format: e.g., `안내문;도움말`
    if let Some((first, _)) = trimmed.split_once(';') {
        let dir = first.trim();
        if !dir.is_empty() && !dir.starts_with("Clickhere:") {
            return Some(dir.to_string());
        }
    }
    None
}

// ── Inline Controls (AutoNum, NewNum, PageNum, Dutmal, Compose, TrackChange) ─

pub(crate) fn parse_auto_num_kind(raw: Option<&str>) -> AutoNumKind {
    match raw.unwrap_or("PAGE").trim().to_ascii_uppercase().as_str() {
        "FOOTNOTE" => AutoNumKind::Footnote,
        "ENDNOTE" => AutoNumKind::Endnote,
        "PICTURE" => AutoNumKind::Picture,
        "TABLE" => AutoNumKind::Table,
        "EQUATION" => AutoNumKind::Equation,
        "TOTAL_PAGE" => AutoNumKind::TotalPage,
        _ => AutoNumKind::Page,
    }
}

pub(crate) fn parse_auto_num_start(e: &BytesStart<'_>) -> AutoNum {
    AutoNum {
        kind: parse_auto_num_kind(attr_str(e, "numType").as_deref()),
        assigned_number: attr_u16(e, "num").unwrap_or(1),
        ..AutoNum::default()
    }
}

pub(crate) fn apply_auto_num_format(e: &BytesStart<'_>, an: &mut AutoNum) {
    if let Some(t) = attr_str(e, "type") {
        an.format = NumberFormat::from_hwpx_str(&t);
    }
    an.user_symbol = attr_str(e, "userChar").and_then(|s| s.chars().next());
    if let Some(p) = attr_str(e, "prefixChar") {
        an.prefix = p;
    }
    if let Some(s) = attr_str(e, "suffixChar") {
        an.suffix = s;
    }
    if let Some(sup) = attr_bool(e, "supscript") {
        an.superscript = sup;
    }
}

pub(crate) fn parse_new_num(e: &BytesStart<'_>) -> NewNum {
    NewNum {
        kind: parse_auto_num_kind(attr_str(e, "numType").as_deref()),
        number: attr_u16(e, "num").unwrap_or(1),
    }
}

pub(crate) fn parse_page_num(e: &BytesStart<'_>) -> PageNumPos {
    let position = match attr_str(e, "pos")
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "TOP_LEFT" => PageNumPosition::TopLeft,
        "TOP_CENTER" => PageNumPosition::TopCenter,
        "TOP_RIGHT" => PageNumPosition::TopRight,
        "BOTTOM_LEFT" => PageNumPosition::BottomLeft,
        "BOTTOM_CENTER" => PageNumPosition::BottomCenter,
        "BOTTOM_RIGHT" => PageNumPosition::BottomRight,
        "OUTSIDE_TOP" => PageNumPosition::OutsideTop,
        "OUTSIDE_BOTTOM" => PageNumPosition::OutsideBottom,
        "INSIDE_TOP" => PageNumPosition::InsideTop,
        "INSIDE_BOTTOM" => PageNumPosition::InsideBottom,
        _ => PageNumPosition::None,
    };
    let format = attr_str(e, "formatType")
        .map(|s| NumberFormat::from_hwpx_str(&s))
        .unwrap_or(NumberFormat::Digit);
    let side_char = attr_str(e, "sideChar").and_then(|s| s.chars().next());
    PageNumPos {
        format,
        position,
        user_symbol: None,
        prefix: String::new(),
        suffix: String::new(),
        side_char,
        dash: side_char == Some('-'),
    }
}

pub(crate) fn parse_page_num_ctrl(e: &BytesStart<'_>) -> PageNumCtrl {
    PageNumCtrl {
        page_starts_on: parse_apply_target(attr_str(e, "pageStartsOn").as_deref()),
    }
}

pub(crate) fn parse_page_hiding(e: &BytesStart<'_>) -> PageHidingFlags {
    PageHidingFlags {
        hide_header: attr_bool(e, "hideHeader").unwrap_or(false),
        hide_footer: attr_bool(e, "hideFooter").unwrap_or(false),
        hide_master_page: attr_bool(e, "hideMasterPage").unwrap_or(false),
        hide_border: attr_bool(e, "hideBorder").unwrap_or(false),
        hide_fill: attr_bool(e, "hideFill").unwrap_or(false),
        hide_page_num: attr_bool(e, "hidePageNum").unwrap_or(false),
    }
}

pub(crate) fn parse_bookmark(e: &BytesStart<'_>) -> BookmarkControl {
    BookmarkControl {
        name: attr_str(e, "name").unwrap_or_default(),
    }
}

pub(crate) fn parse_dutmal_start(e: &BytesStart<'_>) -> RubyText {
    let pos_type = match attr_str(e, "posType")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "BOTTOM" => RubyPosition::Bottom,
        "CENTER" => RubyPosition::Center,
        _ => RubyPosition::Top,
    };
    let align = match attr_str(e, "align")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "JUSTIFY" => RubyAlign::Justify,
        "LEFT" => RubyAlign::Left,
        "RIGHT" => RubyAlign::Right,
        "DISTRIBUTE" => RubyAlign::Distribute,
        "DISTRIBUTE_SPACE" | "DIVIDE" => RubyAlign::Divide,
        _ => RubyAlign::Center,
    };
    let sz_ratio = attr_u16(e, "szRatio").unwrap_or(50).min(255) as u8;
    let option = attr_u32(e, "option").unwrap_or(0);
    let style_id_ref = attr_u16(e, "styleIDRef");
    RubyText {
        main_text: String::new(),
        ruby_text: String::new(),
        pos_type,
        align,
        sz_ratio,
        option,
        style_id_ref,
    }
}

pub(crate) fn parse_compose_start(e: &BytesStart<'_>) -> CharOverlap {
    let border_type = match attr_str(e, "circleType")
        .unwrap_or_default()
        .to_ascii_uppercase()
        .as_str()
    {
        "SHAPE_CIRCLE" | "CIRCLE" => CharOverlapBorder::Circle,
        "SHAPE_RECTANGLE" | "SQUARE" => CharOverlapBorder::Square,
        "SHAPE_TRIANGLE" | "TRIANGLE" => CharOverlapBorder::Triangle,
        "SHAPE_RHOMBUS" | "DIAMOND" => CharOverlapBorder::Diamond,
        "SHAPE_REVERSE_TRIANGLE" | "INVERSE_TRIANGLE" => CharOverlapBorder::InverseTriangle,
        "SHAPE_PENTAGON" | "PENTAGON" => CharOverlapBorder::Pentagon,
        "SHAPE_HEXAGON" | "HEXAGON" => CharOverlapBorder::Hexagon,
        _ => CharOverlapBorder::None,
    };
    let chars = attr_str(e, "composeText").unwrap_or_default();
    let inner_char_size = attr_i32(e, "charSz").unwrap_or(100) as i16;
    let expansion = attr_i32(e, "checkable").unwrap_or(0) as i16;
    CharOverlap {
        chars,
        border_type,
        inner_char_size,
        expansion,
        char_shape_ids: Vec::new(),
    }
}

pub(crate) fn parse_title_mark(e: &BytesStart<'_>, pos: u32) -> TitleMark {
    TitleMark {
        pos,
        ignore: attr_bool(e, "ignore").unwrap_or(false),
    }
}

pub(crate) fn parse_markpen_color(e: &BytesStart<'_>) -> ColorRef {
    parse_color_opt(attr_str(e, "color").as_deref()).unwrap_or(ColorRef::rgb(255, 255, 0))
}

pub(crate) fn parse_track_change_marker(
    name: &str,
    e: &BytesStart<'_>,
    pos: u32,
) -> Option<TrackChangeMarker> {
    let kind = match name {
        "insertBegin" => TrackChangeMarkerKind::InsertBegin,
        "insertEnd" => TrackChangeMarkerKind::InsertEnd,
        "deleteBegin" => TrackChangeMarkerKind::DeleteBegin,
        "deleteEnd" => TrackChangeMarkerKind::DeleteEnd,
        _ => return None,
    };
    let tc_id = attr_u32(e, "TcId")
        .or_else(|| attr_u32(e, "tcId"))
        .or_else(|| attr_u32(e, "Id"))
        .unwrap_or(0);
    let para_end = attr_bool(e, "paraend").unwrap_or(false);
    Some(TrackChangeMarker {
        pos,
        tc_id,
        kind,
        para_end,
    })
}

pub(crate) fn parse_indexmark_empty(e: &BytesStart<'_>) -> IndexMarkControl {
    IndexMarkControl {
        first_key: attr_str(e, "firstKey").unwrap_or_default(),
        second_key: attr_str(e, "secondKey").unwrap_or_default(),
    }
}

pub(crate) fn parse_memo_start(e: &BytesStart<'_>) -> MemoEntry {
    MemoEntry {
        memo_shape_id: attr_u16(e, "memoShapeIDRef").unwrap_or(0),
        author: attr_str(e, "author").unwrap_or_default(),
        timestamp: attr_str(e, "date").unwrap_or_default(),
        number: attr_u32(e, "id").unwrap_or(0),
        paragraphs: Vec::new(),
        raw_data: None,
    }
}

/// Apply `<hp:subList>` attributes onto a `Paragraph` list holder (caption/header/footer/cell).
#[allow(dead_code)]
pub(crate) fn parse_sublist_dimensions(e: &BytesStart<'_>) -> (HwpUnit, HwpUnit) {
    (
        HwpUnit::new(attr_i32(e, "textWidth").unwrap_or(0)),
        HwpUnit::new(attr_i32(e, "textHeight").unwrap_or(0)),
    )
}

#[allow(dead_code)]
pub(crate) fn push_para_to_vec(v: &mut Vec<Paragraph>, p: Paragraph) {
    v.push(p);
}
