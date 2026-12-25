//! Container-Scoped Float Anchoring & Caption Auto-Numbering (Campaign 2, §2.2.8).
//!
//! Enforces Hancom origin, clipping, paint-plane, and exclusion-isolation rules across every
//! anchor container scope (`BodyPage`, `BodyColumn`, `Header`, `Footer`, `MasterPage`,
//! `TableCell`, `TextBox`), plus deterministic caption auto-numbering (`표 1`, `그림 1`,
//! `수식 1`) supporting all 19 Hancom [`NumberFormat`] variants and per-section restarts.

use crate::model::docinfo::NumberFormat;
use crate::model::shapes::{HorzRelTo, ObjNumberingType, VertRelTo};
use crate::paint::PaintPlane;
use crate::renderer::float_placement::anchor::{
    AnchorContext, FloatBox, FloatPlacementRequest, GEOM_EPS, ResolvedFloat, rects_overlap,
    resolve_float_rect,
};
use crate::renderer::float_placement::exclusion::FloatExclusionField;
use crate::units::RectPx;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Owning container scope in which a floating object is anchored (spec §2.2.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum AnchorContainerScope {
    /// Standard document body page scope.
    #[default]
    BodyPage,
    /// Multi-column document body scope.
    BodyColumn,
    /// Running page header (`머리말`): `Page`/`Paper` floats may position anywhere on the sheet,
    /// but NEVER exclude main body text.
    Header,
    /// Running page footer (`꼬리말`): `Page`/`Paper` floats may position anywhere on the sheet,
    /// but NEVER exclude main body text.
    Footer,
    /// Master page (`바탕쪽`): never excludes body text; paint plane capped to
    /// `MasterBackground` (or `FloatOverlay` when `master_front == true`).
    MasterPage { master_front: bool },
    /// Table cell inner content scope: strictly isolated to the owning cell's local exclusion field;
    /// expands cell auto-height when `flow_with_text == true`.
    TableCell,
    /// Drawing textbox (`drawText`) inner scope: strictly clamped and isolated to the textbox rect.
    TextBox,
}

impl AnchorContainerScope {
    /// Return `true` iff floats in this scope may register text-exclusion zones in the main body.
    pub const fn affects_body_exclusion(self) -> bool {
        matches!(self, Self::BodyPage | Self::BodyColumn)
    }

    /// Resolve the effective Paint IR v2 [`PaintPlane`] for a float placed in this scope.
    pub const fn resolve_paint_plane(self, float_box: &FloatBox) -> PaintPlane {
        match self {
            Self::MasterPage { master_front } => {
                if master_front {
                    PaintPlane::FloatOverlay
                } else {
                    PaintPlane::MasterBackground
                }
            }
            _ => float_box.paint_plane(),
        }
    }
}

/// Complete scoped anchor context combining physical page geometry, container scope,
/// container inner rect, and `LayoutCompatibility` overlap policy.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScopedAnchorContext {
    pub anchor: AnchorContext,
    pub scope: AnchorContainerScope,
    /// Inner content rectangle of the owning container (header/footer/master/cell/textbox).
    /// For `BodyPage` / `BodyColumn`, defaults to `anchor.page_rect` / `anchor.column_rect`.
    pub container_rect: RectPx,
    /// Hancom `LayoutCompatibility` `overlap_both_allow_overlap` flag (default `true` for HWP 2010+):
    /// when `true`, two floats may overlap ONLY if BOTH set `allow_overlap == true`.
    pub overlap_both_allow_overlap: bool,
}

impl ScopedAnchorContext {
    pub fn body_page(anchor: AnchorContext) -> Self {
        Self {
            container_rect: anchor.page_rect,
            anchor,
            scope: AnchorContainerScope::BodyPage,
            overlap_both_allow_overlap: true,
        }
    }

    pub fn body_column(anchor: AnchorContext) -> Self {
        Self {
            container_rect: anchor.column_rect,
            anchor,
            scope: AnchorContainerScope::BodyColumn,
            overlap_both_allow_overlap: true,
        }
    }

    pub fn header(anchor: AnchorContext, header_rect: RectPx) -> Self {
        Self {
            anchor,
            scope: AnchorContainerScope::Header,
            container_rect: header_rect,
            overlap_both_allow_overlap: true,
        }
    }

    pub fn footer(anchor: AnchorContext, footer_rect: RectPx) -> Self {
        Self {
            anchor,
            scope: AnchorContainerScope::Footer,
            container_rect: footer_rect,
            overlap_both_allow_overlap: true,
        }
    }

    pub fn master_page(anchor: AnchorContext, master_rect: RectPx, master_front: bool) -> Self {
        Self {
            anchor,
            scope: AnchorContainerScope::MasterPage { master_front },
            container_rect: master_rect,
            overlap_both_allow_overlap: true,
        }
    }

    pub fn table_cell(anchor: AnchorContext, cell_inner_rect: RectPx) -> Self {
        Self {
            anchor,
            scope: AnchorContainerScope::TableCell,
            container_rect: cell_inner_rect,
            overlap_both_allow_overlap: true,
        }
    }

    pub fn text_box(anchor: AnchorContext, textbox_inner_rect: RectPx) -> Self {
        Self {
            anchor,
            scope: AnchorContainerScope::TextBox,
            container_rect: textbox_inner_rect,
            overlap_both_allow_overlap: true,
        }
    }
}

/// Output of [`resolve_scoped_float`].
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedFloatPlacement {
    pub resolved: ResolvedFloat,
    pub scope: AnchorContainerScope,
    /// `true` ONLY for `BodyPage` / `BodyColumn`; strictly `false` for `Header`, `Footer`,
    /// `MasterPage`, `TableCell`, and `TextBox`.
    pub affects_body_exclusion: bool,
    /// Optional clipping rectangle imposed by the owning container (`None` for sheet-positioned
    /// header/footer/master floats and unclamped body floats).
    pub clip_rect: Option<RectPx>,
    /// Effective Paint IR v2 [`PaintPlane`] after applying scope caps (e.g. `MasterPage`).
    pub paint_plane: PaintPlane,
    /// Required minimum inner cell height (from `container_rect.y`) so a `TableCell` float
    /// with `flow_with_text == true` expands cell auto-height without clipping (`0.0` otherwise).
    pub cell_min_height_expansion: f64,
}

/// Resolve a float inside an explicit [`ScopedAnchorContext`], enforcing exact Hancom origin,
/// clipping, plane, overlap, and cell-height expansion semantics (spec §2.2.8).
pub fn resolve_scoped_float(
    req: &FloatPlacementRequest,
    scoped_ctx: &ScopedAnchorContext,
    local_existing: &[FloatBox],
) -> ScopedFloatPlacement {
    let scope = scoped_ctx.scope;
    let container = scoped_ctx.container_rect;
    let is_sheet_rel_h = matches!(req.horz_rel_to, HorzRelTo::Page | HorzRelTo::Paper);
    let is_sheet_rel_v = matches!(req.vert_rel_to, VertRelTo::Page | VertRelTo::Paper);

    // Build effective AnchorContext & request tailored to the container scope.
    let mut eff_ctx = scoped_ctx.anchor;
    let mut eff_req = req.clone();

    match scope {
        AnchorContainerScope::BodyPage | AnchorContainerScope::BodyColumn => {}
        AnchorContainerScope::Header
        | AnchorContainerScope::Footer
        | AnchorContainerScope::MasterPage { .. } => {
            // Para/Line/Char/Column resolve inside the header/footer/master container;
            // Page/Paper retain physical sheet / printable page coordinates so seals, letterheads,
            // and watermarks anchored inside headers position anywhere on the sheet!
            eff_ctx.column_rect = container;
            eff_ctx.para_rect = clamp_subrect_to_container(eff_ctx.para_rect, container);
            eff_ctx.char_rect = clamp_point_rect_to_container(eff_ctx.char_rect, container);
            if is_sheet_rel_h || is_sheet_rel_v {
                // Sheet-relative header/footer/master floats must not be clamped to container bounds
                // or deferred as body overflow!
                eff_req.clamp_to_bounds = false;
                eff_req.flow_with_text = false;
            } else {
                eff_ctx.page_rect = container;
            }
        }
        AnchorContainerScope::TableCell => {
            eff_ctx.column_rect = container;
            eff_ctx.para_rect = clamp_subrect_to_container(eff_ctx.para_rect, container);
            eff_ctx.char_rect = clamp_point_rect_to_container(eff_ctx.char_rect, container);
            if req.flow_with_text {
                // When flow_with_text == true inside a cell, all origins stay inside the cell rect
                // and bottom overflow expands the cell auto-height rather than deferring to next page.
                eff_ctx.page_rect = container;
                eff_ctx.paper_rect = container;
            } else if !is_sheet_rel_h && !is_sheet_rel_v {
                eff_ctx.page_rect = container;
            }
        }
        AnchorContainerScope::TextBox => {
            // TextBox strictly anchors and clamps all origins inside textbox inner rect.
            eff_ctx.paper_rect = container;
            eff_ctx.page_rect = container;
            eff_ctx.column_rect = container;
            eff_ctx.para_rect = clamp_subrect_to_container(eff_ctx.para_rect, container);
            eff_ctx.char_rect = clamp_point_rect_to_container(eff_ctx.char_rect, container);
            eff_req.clamp_to_bounds = true;
        }
    }

    // Run standard coordinate resolution (passing empty existing list first if we need
    // Hancom `overlap_both_allow_overlap` semantics so we apply the exact pairwise rule below).
    let mut resolved = if scoped_ctx.overlap_both_allow_overlap {
        let mut r = resolve_float_rect(&eff_req, &eff_ctx, &[]);
        apply_compat_overlap_pushdown(&mut r, &eff_req, &eff_ctx, local_existing, true);
        r
    } else {
        resolve_float_rect(&eff_req, &eff_ctx, local_existing)
    };

    // For TextBox, also clamp bottom if float fits vertically within textbox height.
    if scope == AnchorContainerScope::TextBox {
        let comp = resolved.float_box.composite_rect();
        if comp.height <= container.height + GEOM_EPS {
            let max_y = container.y + container.height - comp.height;
            if comp.y > max_y {
                let dy = max_y - comp.y;
                resolved.float_box.translate(0.0, dy);
            }
        }
        resolved.overflows_page = false;
    }

    // For Header/Footer/MasterPage, floats never trigger body pagination deferral.
    if matches!(
        scope,
        AnchorContainerScope::Header
            | AnchorContainerScope::Footer
            | AnchorContainerScope::MasterPage { .. }
    ) {
        resolved.overflows_page = false;
    }

    // For TableCell with flow_with_text == true, compute auto-height expansion so cell grows to fit.
    let cell_min_height_expansion =
        if scope == AnchorContainerScope::TableCell && req.flow_with_text {
            let comp = resolved.float_box.composite_rect();
            resolved.overflows_page = false;
            (comp.y + comp.height - container.y).max(0.0)
        } else {
            0.0
        };

    let clip_rect = match scope {
        AnchorContainerScope::BodyPage => None,
        AnchorContainerScope::BodyColumn => {
            if is_sheet_rel_h || is_sheet_rel_v {
                None
            } else {
                Some(scoped_ctx.anchor.column_rect)
            }
        }
        AnchorContainerScope::Header | AnchorContainerScope::Footer => {
            if is_sheet_rel_h || is_sheet_rel_v {
                None
            } else {
                Some(container)
            }
        }
        AnchorContainerScope::MasterPage { .. } => None,
        AnchorContainerScope::TableCell => {
            if !req.flow_with_text && (is_sheet_rel_h || is_sheet_rel_v) {
                None
            } else {
                Some(container)
            }
        }
        AnchorContainerScope::TextBox => Some(container),
    };

    let paint_plane = scope.resolve_paint_plane(&resolved.float_box);

    ScopedFloatPlacement {
        resolved,
        scope,
        affects_body_exclusion: scope.affects_body_exclusion(),
        clip_rect,
        paint_plane,
        cell_min_height_expansion,
    }
}

/// Apply pairwise overlap push-down honoring Hancom `overlap_both_allow_overlap`:
/// - When `both_must_allow == true`: two floats collide unless BOTH have `allow_overlap == true`.
/// - When `both_must_allow == false`: no collision if the incoming float has `allow_overlap == true`.
fn apply_compat_overlap_pushdown(
    resolved: &mut ResolvedFloat,
    req: &FloatPlacementRequest,
    ctx: &AnchorContext,
    existing: &[FloatBox],
    both_must_allow: bool,
) {
    if !req.wrap_mode.participates_in_overlap() {
        return;
    }
    if !both_must_allow && req.allow_overlap {
        return;
    }

    let max_iters = existing.len().saturating_add(4);
    for _ in 0..max_iters {
        let cand_excl = resolved.float_box.exclusion_rect();
        let mut max_blocker_bottom: Option<f64> = None;

        for other in existing {
            if !other.wrap_mode.participates_in_overlap() {
                continue;
            }
            if both_must_allow && req.allow_overlap && other.allow_overlap {
                continue;
            }
            let other_excl = other.exclusion_rect();
            if rects_overlap(cand_excl, other_excl) {
                let bottom = other_excl.y + other_excl.height;
                max_blocker_bottom = Some(match max_blocker_bottom {
                    Some(prev) => prev.max(bottom),
                    None => bottom,
                });
            }
        }

        if let Some(target_excl_top) = max_blocker_bottom {
            let dy = target_excl_top - cand_excl.y;
            if dy > GEOM_EPS {
                resolved.float_box.translate(0.0, dy);
                resolved.pushed_down_by += dy;
                continue;
            }
        }
        break;
    }

    let comp = resolved.float_box.composite_rect();
    let page_bottom = ctx.page_rect.y + ctx.page_rect.height;
    resolved.overflows_page = req.flow_with_text && (comp.y + comp.height > page_bottom + GEOM_EPS);
}

fn clamp_subrect_to_container(sub: RectPx, container: RectPx) -> RectPx {
    let x = sub
        .x
        .clamp(container.x, container.x + container.width.max(0.0));
    let y = sub
        .y
        .clamp(container.y, container.y + container.height.max(0.0));
    let max_w = (container.x + container.width - x).max(0.0);
    let max_h = (container.y + container.height - y).max(0.0);
    let width = if sub.width > GEOM_EPS {
        sub.width.min(max_w)
    } else {
        max_w
    };
    let height = if sub.height > GEOM_EPS {
        sub.height.min(max_h)
    } else {
        max_h
    };
    RectPx {
        x,
        y,
        width,
        height,
    }
}

fn clamp_point_rect_to_container(pt: RectPx, container: RectPx) -> RectPx {
    let x =
        pt.x.clamp(container.x, container.x + container.width.max(0.0));
    let y =
        pt.y.clamp(container.y, container.y + container.height.max(0.0));
    RectPx {
        x,
        y,
        width: pt.width.min((container.x + container.width - x).max(0.0)),
        height: pt.height.min((container.y + container.height - y).max(0.0)),
    }
}

/// Multi-scope float manager maintaining strictly isolated [`FloatExclusionField`]s for
/// document body, headers, footers, master pages, table cells, and textboxes.
#[derive(Debug, Clone, Default)]
pub struct ScopedFloatManager {
    body: FloatExclusionField,
    header: FloatExclusionField,
    footer: FloatExclusionField,
    master: FloatExclusionField,
    table_cells: BTreeMap<usize, FloatExclusionField>,
    text_boxes: BTreeMap<usize, FloatExclusionField>,
}

impl ScopedFloatManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Place a float in `scoped_ctx` (with optional `container_id` for `TableCell` / `TextBox`),
    /// registering its exclusion zone strictly inside its owning scope's [`FloatExclusionField`].
    pub fn place_scoped(
        &mut self,
        req: &FloatPlacementRequest,
        scoped_ctx: &ScopedAnchorContext,
        container_id: usize,
    ) -> ScopedFloatPlacement {
        let field = self.field_mut_for(scoped_ctx.scope, container_id);
        let placement = resolve_scoped_float(req, scoped_ctx, field.floats());
        field.push(placement.resolved.float_box.clone());
        placement
    }

    pub fn body_field(&self) -> &FloatExclusionField {
        &self.body
    }

    pub fn header_field(&self) -> &FloatExclusionField {
        &self.header
    }

    pub fn footer_field(&self) -> &FloatExclusionField {
        &self.footer
    }

    pub fn master_field(&self) -> &FloatExclusionField {
        &self.master
    }

    pub fn table_cell_field(&self, cell_id: usize) -> Option<&FloatExclusionField> {
        self.table_cells.get(&cell_id)
    }

    pub fn text_box_field(&self, textbox_id: usize) -> Option<&FloatExclusionField> {
        self.text_boxes.get(&textbox_id)
    }

    fn field_mut_for(
        &mut self,
        scope: AnchorContainerScope,
        container_id: usize,
    ) -> &mut FloatExclusionField {
        match scope {
            AnchorContainerScope::BodyPage | AnchorContainerScope::BodyColumn => &mut self.body,
            AnchorContainerScope::Header => &mut self.header,
            AnchorContainerScope::Footer => &mut self.footer,
            AnchorContainerScope::MasterPage { .. } => &mut self.master,
            AnchorContainerScope::TableCell => self.table_cells.entry(container_id).or_default(),
            AnchorContainerScope::TextBox => self.text_boxes.entry(container_id).or_default(),
        }
    }
}

/// Configuration for automatic caption numbering of one object category (`표`, `그림`, `수식`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionNumberingRule {
    /// Leading label prefix (e.g. `"표 "`, `"그림 "`, `"수식 "`).
    pub prefix: String,
    /// Optional trailing suffix (e.g. `""` or `"."`).
    pub suffix: String,
    /// Hancom 19-variant numbering format (`Digit`, `UpperRoman`, `HangulSyllable`, etc.).
    pub format: NumberFormat,
    /// Starting counter value (default `1`).
    pub start_number: u32,
    /// When `true`, counter resets to `start_number` at the start of every new section.
    pub restart_per_section: bool,
    /// Optional section prefix separator (e.g. `Some("-")` produces `"표 2-1"` in section 2).
    pub section_prefix_separator: Option<String>,
    /// Optional character used when `format == NumberFormat::UserChar`.
    pub user_char: Option<char>,
}

impl CaptionNumberingRule {
    pub fn default_for(kind: ObjNumberingType) -> Self {
        let prefix = match kind {
            ObjNumberingType::Table => "표 ",
            ObjNumberingType::Picture => "그림 ",
            ObjNumberingType::Equation => "수식 ",
            ObjNumberingType::None => "",
        };
        Self {
            prefix: prefix.to_string(),
            suffix: String::new(),
            format: NumberFormat::Digit,
            start_number: 1,
            restart_per_section: false,
            section_prefix_separator: None,
            user_char: None,
        }
    }
}

/// Formatted caption auto-number produced by [`CaptionNumberingTracker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedCaptionNumber {
    pub kind: ObjNumberingType,
    pub number: u32,
    pub formatted_number: String,
    pub label: String,
}

/// Stateful auto-numbering tracker for Hancom object captions (`표 1`, `그림 1`, `수식 1`)
/// supporting all 19 [`NumberFormat`]s, custom prefixes, and per-section counter restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionNumberingTracker {
    section_index: u32,
    rules: BTreeMap<u8, CaptionNumberingRule>,
    counters: BTreeMap<u8, u32>,
}

impl Default for CaptionNumberingTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptionNumberingTracker {
    /// Create a tracker initialized with canonical Hancom Korean prefixes (`표 `, `그림 `, `수식 `)
    /// and `NumberFormat::Digit` starting at `1`.
    pub fn new() -> Self {
        let mut rules = BTreeMap::new();
        for kind in [
            ObjNumberingType::Table,
            ObjNumberingType::Picture,
            ObjNumberingType::Equation,
        ] {
            rules.insert(kind.to_hwp5(), CaptionNumberingRule::default_for(kind));
        }
        Self {
            section_index: 1,
            rules,
            counters: BTreeMap::new(),
        }
    }

    /// Customize the numbering rule for `kind` (`Table`, `Picture`, or `Equation`).
    pub fn set_rule(&mut self, kind: ObjNumberingType, rule: CaptionNumberingRule) {
        if kind != ObjNumberingType::None {
            self.rules.insert(kind.to_hwp5(), rule);
        }
    }

    /// Retrieve the active rule for `kind`.
    pub fn rule(&self, kind: ObjNumberingType) -> Option<&CaptionNumberingRule> {
        self.rules.get(&kind.to_hwp5())
    }

    /// Reset a specific category counter to `start` (the next call to `next_for(kind)` returns `start`).
    pub fn reset_category(&mut self, kind: ObjNumberingType, start: u32) {
        if kind == ObjNumberingType::None {
            return;
        }
        if let Some(rule) = self.rules.get_mut(&kind.to_hwp5()) {
            rule.start_number = start;
        }
        self.counters.remove(&kind.to_hwp5());
    }

    /// Notify the tracker that a new document section (1-based `section_1based`) has begun,
    /// resetting every category whose `restart_per_section` is `true` (or when `force_restart_all` is `true`).
    pub fn on_section_start(&mut self, section_1based: u32, force_restart_all: bool) {
        self.section_index = section_1based.max(1);
        let to_reset: Vec<u8> = self
            .rules
            .iter()
            .filter_map(|(&k, r)| (force_restart_all || r.restart_per_section).then_some(k))
            .collect();
        for k in to_reset {
            self.counters.remove(&k);
        }
    }

    /// Peek the next number that `next_for(kind)` will allocate without advancing the counter.
    pub fn peek_number(&self, kind: ObjNumberingType) -> Option<u32> {
        if kind == ObjNumberingType::None {
            return None;
        }
        let key = kind.to_hwp5();
        let rule = self.rules.get(&key)?;
        Some(
            self.counters
                .get(&key)
                .map_or(rule.start_number, |&prev| prev.saturating_add(1)),
        )
    }

    /// Allocate and format the next caption auto-number for `kind` (`표 1`, `그림 1`, `수식 1`, ...).
    ///
    /// Returns `None` for `ObjNumberingType::None`.
    pub fn next_for(&mut self, kind: ObjNumberingType) -> Option<FormattedCaptionNumber> {
        if kind == ObjNumberingType::None {
            return None;
        }
        let key = kind.to_hwp5();
        let rule = self
            .rules
            .entry(key)
            .or_insert_with(|| CaptionNumberingRule::default_for(kind))
            .clone();

        let next_num = self
            .counters
            .get(&key)
            .map_or(rule.start_number, |&prev| prev.saturating_add(1));
        self.counters.insert(key, next_num);

        let num_str = rule.format.format_number(next_num, rule.user_char);
        let formatted_number = match &rule.section_prefix_separator {
            Some(sep) => format!("{}{sep}{num_str}", self.section_index),
            None => num_str,
        };
        let label = format!("{}{}{}", rule.prefix, formatted_number, rule.suffix);

        Some(FormattedCaptionNumber {
            kind,
            number: next_num,
            formatted_number,
            label,
        })
    }
}
