//! Page furniture engine (Spec §4.3–§4.5):
//! - `Both` / `Even` / `Odd` header & footer selection (specific overrides `Both`)
//! - `PageHidingFlags` suppression (`hide_header`, `hide_footer`, `hide_master_page`,
//!   `hide_border`, `hide_fill`, `hide_page_num`)
//! - `RichMasterPage` selection & z-plane routing (`BehindText` / `MasterBackground` vs
//!   `master_front` / `PageForeground`)
//! - `PageBorderFill` (`Both`/`Even`/`Odd`, `PaperBased` vs `BodyBased`, `header_inside`/`footer_inside`,
//!   `PageFillArea::{Paper, Page, Content}`, all 18 border styles + solid/gradient/hatch/image fills)
//! - `WatermarkSpec` (diagonal rotated translucent text + washout-tone image watermark)
//! - `LineNumberShape` (`Continuous`, `RestartPage`, `RestartSection`, `count_by`, `distance`)
//! - `AutoNum` / `NewNum` counters & `PageNumPos` (all 10 active Hancom positions with facing-page mirror)

use crate::model::{
    ApplyPageTarget, AutoNum, AutoNumKind, BorderLineStyle, DocInfo, DocInfoExt, ImageEffect,
    ImageFill, LineNumberRestart, LineNumberShape, NewNum, PageBorderBasis, PageBorderFill,
    PageDef, PageFillArea, PageHidingFlags, PageNumPos, PageNumPosition, RichBorderFill,
    RichHeaderFooter, RichMasterPage, SectionDef, WatermarkSpec,
};
use crate::paint::{
    BlendMode, BorderLineStyle as PaintBorderLineStyle, GroupMetadata, LayerNode, PaintBrush,
    PaintColor, PaintCommand, PaintPlane, ResourceArena, SemanticRole, TextDecorations,
    Transform2D,
};
use crate::renderer::shapes::picture::detect_image_mime;
use crate::renderer::table_layout::borders::emit_border_edge_commands;
use crate::renderer::table_layout::fills::{
    ResolvedImageFillAsset, emit_fill_brush, emit_image_fill,
};
use crate::units::{ColorRef, HwpUnit, RectPx};
use serde::{Deserialize, Serialize};

/// Resolve effective [`PageHidingFlags`] for a page inside a section.
///
/// Combines section-level `page_hiding` and HWP 5.0 `SectionDef::FLAG_HIDE_*` bits (which apply
/// to the section's first page when `page_in_section == 0`, or when explicitly set on `page_hiding`)
/// with any per-page `RichInlineControl::PageHiding` override.
pub fn effective_page_hiding(
    sec_def: &SectionDef,
    page_in_section: usize,
    page_override: Option<PageHidingFlags>,
) -> PageHidingFlags {
    let mut flags = if page_in_section == 0 {
        PageHidingFlags {
            hide_header: sec_def.page_hiding.hide_header
                || sec_def.has_flag(SectionDef::FLAG_HIDE_HEADER),
            hide_footer: sec_def.page_hiding.hide_footer
                || sec_def.has_flag(SectionDef::FLAG_HIDE_FOOTER),
            hide_master_page: sec_def.page_hiding.hide_master_page
                || sec_def.has_flag(SectionDef::FLAG_HIDE_MASTER_PAGE),
            hide_border: sec_def.page_hiding.hide_border
                || sec_def.has_flag(SectionDef::FLAG_HIDE_BORDER),
            hide_fill: sec_def.page_hiding.hide_fill
                || sec_def.has_flag(SectionDef::FLAG_HIDE_FILL),
            hide_page_num: sec_def.page_hiding.hide_page_num
                || sec_def.has_flag(SectionDef::FLAG_HIDE_PAGE_NUM),
        }
    } else {
        PageHidingFlags::default()
    };

    if let Some(ov) = page_override {
        flags.hide_header |= ov.hide_header;
        flags.hide_footer |= ov.hide_footer;
        flags.hide_master_page |= ov.hide_master_page;
        flags.hide_border |= ov.hide_border;
        flags.hide_fill |= ov.hide_fill;
        flags.hide_page_num |= ov.hide_page_num;
    }
    flags
}

/// Select the active header for 0-based `page_index`: specific `Even`/`Odd` strictly overrides `Both`.
pub fn select_header_for_page(
    headers: &[RichHeaderFooter],
    page_index_0_based: usize,
    hiding: PageHidingFlags,
) -> Option<&RichHeaderFooter> {
    if hiding.hide_header || headers.is_empty() {
        return None;
    }
    let specific_target = if (page_index_0_based + 1).is_multiple_of(2) {
        ApplyPageTarget::Even
    } else {
        ApplyPageTarget::Odd
    };
    headers
        .iter()
        .rev()
        .find(|h| !h.is_footer && h.apply_to == specific_target)
        .or_else(|| {
            headers
                .iter()
                .rev()
                .find(|h| !h.is_footer && h.apply_to == ApplyPageTarget::Both)
        })
}

/// Select the active footer for 0-based `page_index`: specific `Even`/`Odd` strictly overrides `Both`.
pub fn select_footer_for_page(
    footers: &[RichHeaderFooter],
    page_index_0_based: usize,
    hiding: PageHidingFlags,
) -> Option<&RichHeaderFooter> {
    if hiding.hide_footer || footers.is_empty() {
        return None;
    }
    let specific_target = if (page_index_0_based + 1).is_multiple_of(2) {
        ApplyPageTarget::Even
    } else {
        ApplyPageTarget::Odd
    };
    footers
        .iter()
        .rev()
        .find(|f| f.is_footer && f.apply_to == specific_target)
        .or_else(|| {
            footers
                .iter()
                .rev()
                .find(|f| f.is_footer && f.apply_to == ApplyPageTarget::Both)
        })
}

/// Select active master pages for 0-based `page_index` out of `total_pages`,
/// respecting `PageHidingFlags::hide_master_page`, `MasterPageTarget`, `overlap`, and `replace_base`.
pub fn select_master_pages_for_page(
    masters: &[RichMasterPage],
    page_index_0_based: usize,
    total_pages: usize,
    hiding: PageHidingFlags,
) -> Vec<&RichMasterPage> {
    if hiding.hide_master_page || masters.is_empty() {
        return Vec::new();
    }
    let mut selected: Vec<&RichMasterPage> = Vec::new();
    for mp in masters {
        if !mp.apply_to.matches_page(page_index_0_based, total_pages) {
            continue;
        }
        if mp.replace_base || (!mp.overlap && !selected.is_empty()) {
            selected.clear();
        }
        selected.push(mp);
    }
    selected
}

/// Canonical Paint IR v2 replay plane for a [`RichMasterPage`]:
/// `master_front == false` -> `PaintPlane::MasterBackground` (behind body text);
/// `master_front == true` -> `PaintPlane::PageForeground` (above body text & floats).
pub const fn master_page_paint_plane(mp: &RichMasterPage) -> PaintPlane {
    if mp.master_front {
        PaintPlane::PageForeground
    } else {
        PaintPlane::MasterBackground
    }
}

/// Resolve a `RichBorderFill` by `id` from `doc_info_ext` (preferred) or `doc_info` fallback.
pub fn resolve_rich_border_fill(
    id: u16,
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
) -> RichBorderFill {
    if let Some(ext) = doc_info_ext
        && let Some(rbf) = ext
            .rich_border_fills
            .iter()
            .find(|b| b.id == id)
            .or_else(|| ext.rich_border_fills.get(id as usize))
    {
        return rbf.clone();
    }
    RichBorderFill::from(&doc_info.border_fill(id))
}

/// Register binary image data for `bin_id` into `arena` and return a [`ResolvedImageFillAsset`].
pub fn resolve_bin_image_asset(
    bin_id: u16,
    doc_info: &DocInfo,
    arena: &mut ResourceArena,
) -> Option<ResolvedImageFillAsset> {
    let item = doc_info.bin_data.iter().find(|b| b.id == bin_id)?;
    if item.data.is_empty() {
        return None;
    }
    let mime = detect_image_mime(&item.data);
    let resource_id = arena.insert_image(mime, item.data.clone(), None, None);
    Some(ResolvedImageFillAsset {
        resource_id,
        natural_size: None,
    })
}

/// Compute `(border_rect, fill_rect)` for a [`PageBorderFill`] on `page_def`.
pub fn compute_page_border_and_fill_rects(pbf: &PageBorderFill, pd: &PageDef) -> (RectPx, RectPx) {
    let page_w = pd.effective_width().to_px().max(1.0);
    let page_h = pd.effective_height().to_px().max(1.0);

    let ml = pd.margins.left.to_px().max(0.0) + pd.gutter.to_px().max(0.0);
    let mr = pd.margins.right.to_px().max(0.0);
    let mt = pd.margins.top.to_px().max(0.0);
    let mb = pd.margins.bottom.to_px().max(0.0);
    let ct = pd.content_top().to_px();
    let cb = pd.content_bottom().to_px();

    let off_l = pbf.offsets.left.to_px().max(0.0);
    let off_r = pbf.offsets.right.to_px().max(0.0);
    let off_t = pbf.offsets.top.to_px().max(0.0);
    let off_b = pbf.offsets.bottom.to_px().max(0.0);

    let border_rect = match pbf.basis {
        PageBorderBasis::PaperBased => RectPx {
            x: off_l.min(page_w * 0.45),
            y: off_t.min(page_h * 0.45),
            width: (page_w - off_l - off_r).max(1.0),
            height: (page_h - off_t - off_b).max(1.0),
        },
        PageBorderBasis::BodyBased => {
            let base_top = if pbf.header_inside { mt } else { ct };
            let base_bot = if pbf.footer_inside {
                (page_h - mb).max(cb)
            } else {
                cb
            };
            let x = (ml - off_l).max(0.0);
            let y = (base_top - off_t).max(0.0);
            let right = ((page_w - mr) + off_r).min(page_w);
            let bottom = (base_bot + off_b).min(page_h);
            RectPx {
                x,
                y,
                width: (right - x).max(1.0),
                height: (bottom - y).max(1.0),
            }
        }
    };

    let fill_rect = match pbf.fill_area {
        PageFillArea::Paper => RectPx {
            x: 0.0,
            y: 0.0,
            width: page_w,
            height: page_h,
        },
        PageFillArea::Page => RectPx {
            x: ml,
            y: mt,
            width: (page_w - ml - mr).max(1.0),
            height: (page_h - mt - mb).max(1.0),
        },
        PageFillArea::Content => border_rect,
    };

    (border_rect, fill_rect)
}

/// Emit Paint IR v2 commands for a page's [`PageBorderFill`] (resolving `Both`/`Even`/`Odd`,
/// honoring `hide_border` and `hide_fill`, supporting all 18 border styles + solid/gradient/hatch/image fills).
///
/// Any gradient brushes encountered are registered into `arena` for downstream deduplication.
pub fn emit_page_border_fill(
    sec_def: &SectionDef,
    page_index_0_based: usize,
    hiding: PageHidingFlags,
    doc_info: &DocInfo,
    doc_info_ext: Option<&DocInfoExt>,
    arena: &mut ResourceArena,
) -> Option<LayerNode> {
    let pbf = sec_def.resolve_page_border_fill(page_index_0_based);
    if pbf.border_fill_id == 0 {
        return None;
    }
    if hiding.hide_border && hiding.hide_fill {
        return None;
    }

    let rbf = resolve_rich_border_fill(pbf.border_fill_id, doc_info, doc_info_ext);
    let (border_rect, fill_rect) = compute_page_border_and_fill_rects(pbf, &sec_def.page_def.page);
    let mut cmds = Vec::new();

    if !hiding.hide_fill {
        // Resolve image assets lazily via RefCell so `emit_fill_brush` stays borrow-clean.
        let arena_cell = std::cell::RefCell::new(&mut *arena);
        let resolve_img = |bin_id: u16| -> Option<ResolvedImageFillAsset> {
            let mut a = arena_cell.borrow_mut();
            resolve_bin_image_asset(bin_id, doc_info, &mut a)
        };
        emit_fill_brush(fill_rect, &rbf.fill, &resolve_img, &mut cmds);
        // Deduplicate any generated gradient brushes in the shared `ResourceArena`.
        let mut a = arena_cell.borrow_mut();
        for cmd in &cmds {
            if let PaintCommand::FillRect { brush, .. } = cmd
                && matches!(
                    brush,
                    PaintBrush::LinearGradient { .. }
                        | PaintBrush::RadialGradient { .. }
                        | PaintBrush::ConicalGradient { .. }
                        | PaintBrush::SquareGradient { .. }
                )
            {
                a.insert_gradient(brush.clone());
            }
        }
    }

    if !hiding.hide_border {
        let x0 = border_rect.x;
        let y0 = border_rect.y;
        let x1 = border_rect.x + border_rect.width;
        let y1 = border_rect.y + border_rect.height;

        if rbf.top.style != BorderLineStyle::None {
            let ext = rbf.top.width.to_px().max(0.5) * 0.5;
            emit_border_edge_commands(x0, y0, x1, y0, rbf.top, false, ext, &mut cmds);
        }
        if rbf.bottom.style != BorderLineStyle::None {
            let ext = rbf.bottom.width.to_px().max(0.5) * 0.5;
            emit_border_edge_commands(x0, y1, x1, y1, rbf.bottom, true, ext, &mut cmds);
        }
        if rbf.left.style != BorderLineStyle::None {
            let ext = rbf.left.width.to_px().max(0.5) * 0.5;
            emit_border_edge_commands(x0, y0, x0, y1, rbf.left, false, ext, &mut cmds);
        }
        if rbf.right.style != BorderLineStyle::None {
            let ext = rbf.right.width.to_px().max(0.5) * 0.5;
            emit_border_edge_commands(x1, y0, x1, y1, rbf.right, true, ext, &mut cmds);
        }
    }

    if cmds.is_empty() {
        return None;
    }

    Some(LayerNode::Group {
        transform: None,
        clip: None,
        opacity: 1.0,
        blend_mode: BlendMode::Normal,
        isolation: false,
        metadata: Some(GroupMetadata {
            role: None,
            id: Some(format!("page-border-fill-{page_index_0_based}")),
            label: Some("page-border-fill".to_string()),
            z_order: -10,
            editor_only: false,
        }),
        children: vec![LayerNode::leaf(cmds)],
    })
}

/// Emit a page [`WatermarkSpec`] (diagonal rotated translucent text OR watermark-tone image)
/// and return `(target_plane, LayerNode)`.
pub fn emit_watermark(
    watermark: &WatermarkSpec,
    pd: &PageDef,
    doc_info: &DocInfo,
    arena: &mut ResourceArena,
) -> Option<(PaintPlane, LayerNode)> {
    let page_w = pd.effective_width().to_px().max(1.0);
    let page_h = pd.effective_height().to_px().max(1.0);

    match watermark {
        WatermarkSpec::Text {
            text,
            font_name,
            font_size,
            color,
            alpha,
            rotation_deg,
            behind_text,
        } => {
            if text.is_empty() {
                return None;
            }
            let plane = if *behind_text {
                PaintPlane::MasterBackground
            } else {
                PaintPlane::PageForeground
            };
            let fs = font_size.to_px().clamp(12.0, 240.0);
            let opacity = if *alpha == 0 {
                0.22
            } else {
                (f32::from(*alpha) / 255.0).clamp(0.02, 1.0)
            };
            let est_w = (text.chars().count() as f64) * fs * 0.65;
            let cx = page_w * 0.5;
            let cy = page_h * 0.5;
            let angle = if rotation_deg.is_finite() {
                *rotation_deg
            } else {
                -45.0
            };
            let rot = Transform2D::rotate_around(angle.to_radians(), cx, cy);
            let family = if font_name.trim().is_empty() {
                "'Noto Sans KR', sans-serif".to_string()
            } else {
                font_name.clone()
            };
            let draw_cmd = PaintCommand::DrawText {
                x: cx - est_w * 0.5,
                y: cy + fs * 0.35,
                text: text.clone(),
                font_family: family,
                font_resource_id: None,
                font_size_px: fs,
                bold: true,
                italic: false,
                color: PaintColor::from(*color),
                width_px: est_w.max(1.0),
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            };
            let node = LayerNode::Group {
                transform: Some(rot),
                clip: None,
                opacity,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Watermark),
                    id: Some("watermark-text".to_string()),
                    label: Some("watermark-text".to_string()),
                    z_order: if *behind_text { -5 } else { 5 },
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(vec![draw_cmd])],
            };
            Some((plane, node))
        }
        WatermarkSpec::Image {
            bin_data_id,
            mode,
            brightness,
            contrast,
            alpha,
            behind_text,
        } => {
            let plane = if *behind_text {
                PaintPlane::MasterBackground
            } else {
                PaintPlane::PageForeground
            };
            let asset = resolve_bin_image_asset(*bin_data_id, doc_info, arena)?;
            let img_fill = ImageFill {
                mode: *mode,
                bin_data_id: *bin_data_id,
                brightness: *brightness,
                contrast: *contrast,
                effect: ImageEffect::RealPic,
                alpha: *alpha,
            };
            let page_rect = RectPx {
                x: 0.0,
                y: 0.0,
                width: page_w,
                height: page_h,
            };
            let mut cmds = Vec::new();
            emit_image_fill(page_rect, &img_fill, &|_| Some(asset), &mut cmds);
            if cmds.is_empty() {
                return None;
            }
            let opacity = if *alpha == 0 || *alpha == 255 {
                0.35
            } else {
                (f32::from(*alpha) / 255.0).clamp(0.02, 1.0)
            };
            let node = LayerNode::Group {
                transform: None,
                clip: None,
                opacity,
                blend_mode: BlendMode::Normal,
                isolation: false,
                metadata: Some(GroupMetadata {
                    role: Some(SemanticRole::Watermark),
                    id: Some("watermark-image".to_string()),
                    label: Some("watermark-image".to_string()),
                    z_order: if *behind_text { -5 } else { 5 },
                    editor_only: false,
                }),
                children: vec![LayerNode::leaf(cmds)],
            };
            Some((plane, node))
        }
    }
}

/// Stateful line numbering counter supporting `Continuous`, `RestartPage`, `RestartSection`,
/// `count_by` interval, and `distance` from text margin.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LineNumberState {
    current: u32,
    started: bool,
}

impl LineNumberState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_new_section(&mut self, shape: Option<LineNumberShape>) {
        if let Some(s) = shape
            && (!self.started
                || matches!(
                    s.restart_type,
                    LineNumberRestart::RestartSection | LineNumberRestart::RestartPage
                ))
        {
            self.current = s.start_number.saturating_sub(1);
            self.started = true;
        }
    }

    pub fn on_new_page(&mut self, shape: Option<LineNumberShape>) {
        if let Some(s) = shape
            && s.restart_type == LineNumberRestart::RestartPage
        {
            self.current = s.start_number.saturating_sub(1);
            self.started = true;
        }
    }

    /// Advance line counter by one body line and return `Some(line_number)` when this line
    /// should be labeled according to `shape.count_by` and `shape.restart_type`.
    pub fn next_line(&mut self, shape: Option<LineNumberShape>) -> Option<u32> {
        let s = shape?;
        if s.restart_type == LineNumberRestart::None {
            return None;
        }
        if !self.started {
            self.current = s.start_number.saturating_sub(1);
            self.started = true;
        }
        self.current = self.current.saturating_add(1);
        let step = s.count_by.max(1);
        if step == 1 || self.current.is_multiple_of(step) {
            Some(self.current)
        } else {
            None
        }
    }
}

/// Emit a right-aligned margin line-number `PaintCommand::DrawText` at `distance` left of `col_x0`.
pub fn emit_line_number_command(
    line_num: u32,
    col_x0: f64,
    baseline_y: f64,
    shape: LineNumberShape,
) -> PaintCommand {
    let label = line_num.to_string();
    let fs = 9.0;
    let est_w = (label.len() as f64) * fs * 0.6;
    let dist = shape.distance.to_px().max(4.0);
    let x = (col_x0 - dist - est_w).max(2.0);
    PaintCommand::DrawText {
        x,
        y: baseline_y,
        text: label,
        font_family: "'Noto Sans KR', sans-serif".to_string(),
        font_resource_id: None,
        font_size_px: fs,
        bold: false,
        italic: false,
        color: PaintColor::rgb(100, 116, 139),
        width_px: est_w,
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::default(),
        source_id: None,
        editor_only: false,
    }
}

/// Document-wide automatic numbering counters (`Page`, `TotalPage`, `Footnote`, `Endnote`,
/// `Picture`, `Table`, `Equation`) supporting `NewNum` mid-document resets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoNumCounters {
    pub page: u32,
    pub total_pages: u32,
    pub footnote: u32,
    pub endnote: u32,
    pub picture: u32,
    pub table: u32,
    pub equation: u32,
}

impl Default for AutoNumCounters {
    fn default() -> Self {
        Self {
            page: 1,
            total_pages: 1,
            footnote: 0,
            endnote: 0,
            picture: 0,
            table: 0,
            equation: 0,
        }
    }
}

impl AutoNumCounters {
    pub fn apply_new_num(&mut self, nn: &NewNum) {
        let v = u32::from(nn.number);
        match nn.kind {
            AutoNumKind::Page => self.page = v.max(1),
            AutoNumKind::TotalPage => self.total_pages = v.max(1),
            AutoNumKind::Footnote => self.footnote = v.saturating_sub(1),
            AutoNumKind::Endnote => self.endnote = v.saturating_sub(1),
            AutoNumKind::Picture => self.picture = v.saturating_sub(1),
            AutoNumKind::Table => self.table = v.saturating_sub(1),
            AutoNumKind::Equation => self.equation = v.saturating_sub(1),
        }
    }

    pub fn value_for(&self, kind: AutoNumKind) -> u32 {
        match kind {
            AutoNumKind::Page => self.page,
            AutoNumKind::TotalPage => self.total_pages,
            AutoNumKind::Footnote => self.footnote.max(1),
            AutoNumKind::Endnote => self.endnote.max(1),
            AutoNumKind::Picture => self.picture.max(1),
            AutoNumKind::Table => self.table.max(1),
            AutoNumKind::Equation => self.equation.max(1),
        }
    }

    pub fn increment_and_format(&mut self, an: &AutoNum) -> String {
        let val = match an.kind {
            AutoNumKind::Page => self.page,
            AutoNumKind::TotalPage => self.total_pages,
            AutoNumKind::Footnote => {
                self.footnote += 1;
                self.footnote
            }
            AutoNumKind::Endnote => {
                self.endnote += 1;
                self.endnote
            }
            AutoNumKind::Picture => {
                self.picture += 1;
                self.picture
            }
            AutoNumKind::Table => {
                self.table += 1;
                self.table
            }
            AutoNumKind::Equation => {
                self.equation += 1;
                self.equation
            }
        };
        an.format_value(val)
    }

    pub fn format_current(&self, an: &AutoNum) -> String {
        an.format_value(self.value_for(an.kind))
    }
}

/// Emit Paint IR v2 command for a Hancom [`PageNumPos`] control across all 10 active positions
/// (honoring facing-page `Inside`/`Outside` odd/even parity and `PageHidingFlags::hide_page_num`).
pub fn emit_page_num_pos(
    pos: &PageNumPos,
    page_number: u32,
    page_index_0_based: usize,
    pd: &PageDef,
    hiding: PageHidingFlags,
) -> Option<PaintCommand> {
    if hiding.hide_page_num || pos.position == PageNumPosition::None {
        return None;
    }

    let label = pos.format_page(page_number);
    let fs = 10.5;
    let est_w = (label.chars().count() as f64) * fs * 0.58;

    let page_w = pd.effective_width().to_px();
    let page_h = pd.effective_height().to_px();
    let x_left = pd.margins.left.to_px() + pd.gutter.to_px();
    let content_w = pd.content_width().to_px();
    let x_right = x_left + content_w;
    let x_center = x_left + content_w * 0.5;

    let y_top = (pd.margins.top.to_px() + pd.header_margin.to_px() * 0.5).max(fs + 4.0);
    let y_bot = (page_h - pd.margins.bottom.to_px() - pd.footer_margin.to_px() * 0.35)
        .min(page_h - 6.0)
        .max(pd.content_bottom().to_px() + fs);

    let is_even = (page_index_0_based + 1).is_multiple_of(2);

    let (x, y) = match pos.position {
        PageNumPosition::None => return None,
        PageNumPosition::TopLeft => (x_left, y_top),
        PageNumPosition::TopCenter => (x_center - est_w * 0.5, y_top),
        PageNumPosition::TopRight => ((x_right - est_w).max(x_left), y_top),
        PageNumPosition::BottomLeft => (x_left, y_bot),
        PageNumPosition::BottomCenter => (x_center - est_w * 0.5, y_bot),
        PageNumPosition::BottomRight => ((x_right - est_w).max(x_left), y_bot),
        // Facing pages: Outside = Left on even pages, Right on odd pages.
        PageNumPosition::OutsideTop => {
            if is_even {
                (x_left, y_top)
            } else {
                ((x_right - est_w).max(x_left), y_top)
            }
        }
        PageNumPosition::OutsideBottom => {
            if is_even {
                (x_left, y_bot)
            } else {
                ((x_right - est_w).max(x_left), y_bot)
            }
        }
        // Inside = Right on even pages (binding gutter), Left on odd pages.
        PageNumPosition::InsideTop => {
            if is_even {
                ((x_right - est_w).max(x_left), y_top)
            } else {
                (x_left, y_top)
            }
        }
        PageNumPosition::InsideBottom => {
            if is_even {
                ((x_right - est_w).max(x_left), y_bot)
            } else {
                (x_left, y_bot)
            }
        }
    };

    Some(PaintCommand::DrawText {
        x: x.clamp(0.0, (page_w - est_w).max(0.0)),
        y,
        text: label,
        font_family: "'Noto Serif KR', serif".to_string(),
        font_resource_id: None,
        font_size_px: fs,
        bold: false,
        italic: false,
        color: PaintColor::BLACK,
        width_px: est_w.max(1.0),
        ratio_percent: 100,
        spacing_percent: 0,
        decorations: Box::default(),
        source_id: None,
        editor_only: false,
    })
}

/// Convert `BorderLineStyle` to Paint IR v2 `PaintBorderLineStyle` helper for page furniture.
pub const fn furniture_border_style(style: BorderLineStyle) -> PaintBorderLineStyle {
    crate::renderer::table_layout::borders::model_style_to_paint_style(style)
}

/// Convenience helper constructing a thin horizontal separator rule for headers/footers.
pub fn make_simple_rule(x1: f64, x2: f64, y: f64, width_pt: f64, color: ColorRef) -> PaintCommand {
    PaintCommand::StrokeLine {
        x1,
        y1: y,
        x2,
        y2: y,
        stroke: crate::paint::StrokeStyle::solid(HwpUnit::from_pt(width_pt).to_px().max(0.5)),
        color: PaintColor::from(color),
        border_style: PaintBorderLineStyle::Solid,
    }
}
