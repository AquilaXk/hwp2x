//! Full section transition state machine (Wave 16, 100% WASM-safe).
//!
//! Handles:
//! - Section break kinds: `Continuous`, `NextPage`, `EvenPage`, `OddPage` (with automatic
//!   blank filler page insertion for duplex parity constraints)
//! - Mid-document Portrait ↔ Landscape orientation switches and paper/margin geometry changes
//!   (automatically promoting incompatible `Continuous` transitions to a fresh page)
//! - Running header/footer `link_to_previous` transitive inheritance chain resolution across
//!   `First`, `Even`, and `Odd` slots with explicit `Override` and `Suppress` policies
//! - Page-number resets (`restart_at`) and [`NumberFormat`] switches (`LowerRoman` -> `Digit`
//!   -> `UpperAlpha`, etc.).

use crate::model::{NumberFormat, PageBinding, PageDef, PageHidingFlags};
use crate::units::RectPx;
use serde::{Deserialize, Serialize};

/// Section break initiation rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SectionBreakKind {
    /// Start immediately below the previous section on the same page if page geometry &
    /// orientation are compatible; otherwise promotes to a fresh page.
    Continuous,
    /// Always start on the next physical page.
    #[default]
    NextPage,
    /// Start on the next even-numbered page (inserting a blank filler page if needed).
    EvenPage,
    /// Start on the next odd-numbered page (inserting a blank filler page if needed).
    OddPage,
}

/// Physical page orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum PageOrientation {
    #[default]
    Portrait,
    Landscape,
}

impl PageOrientation {
    /// Derive physical orientation from [`PageDef`] (honoring both `landscape` flag and explicit
    /// swapped `width`/`height`).
    #[inline]
    pub fn from_page_def(page_def: &PageDef) -> Self {
        if page_def.landscape || page_def.effective_width() > page_def.effective_height() {
            Self::Landscape
        } else {
            Self::Portrait
        }
    }
}

/// Basis used when checking `EvenPage` / `OddPage` parity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ParityBasis {
    /// Check parity against 1-based physical sheet number (`physical_page_index + 1`).
    /// Standard for duplex book printing (sheet 1 = recto/odd, sheet 2 = verso/even).
    #[default]
    PhysicalSheet,
    /// Check parity against the logical (displayed) page number.
    LogicalPageNumber,
}

/// Resolved physical page geometry and content box in CSS pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResolvedPageMetrics {
    pub width_px: f64,
    pub height_px: f64,
    pub orientation: PageOrientation,
    pub content_rect: RectPx,
    pub margin_left_px: f64,
    pub margin_right_px: f64,
    pub margin_top_px: f64,
    pub margin_bottom_px: f64,
    pub header_margin_px: f64,
    pub footer_margin_px: f64,
    pub gutter_px: f64,
    pub binding: PageBinding,
}

impl ResolvedPageMetrics {
    /// Compute pixel-space metrics from [`PageDef`] and [`PageBinding`].
    /// In `PageBinding::DuplexSided` mode, even (verso) pages mirror left/right margins and
    /// place the binding gutter along the right inner edge.
    pub fn from_page_def(page_def: &PageDef, binding: PageBinding, is_even_page: bool) -> Self {
        let width_px = page_def.effective_width().to_px().max(1.0);
        let height_px = page_def.effective_height().to_px().max(1.0);
        let orientation = PageOrientation::from_page_def(page_def);

        let raw_left = page_def.margins.left.to_px().max(0.0);
        let raw_right = page_def.margins.right.to_px().max(0.0);
        let margin_top_px = page_def.margins.top.to_px().max(0.0);
        let margin_bottom_px = page_def.margins.bottom.to_px().max(0.0);
        let header_margin_px = page_def.header_margin.to_px().max(0.0);
        let footer_margin_px = page_def.footer_margin.to_px().max(0.0);
        let gutter_px = page_def.gutter.to_px().max(0.0);

        let (margin_left_px, margin_right_px, content_x) =
            if matches!(binding, PageBinding::DuplexSided) && is_even_page {
                (raw_right, raw_left, raw_right)
            } else {
                (raw_left, raw_right, raw_left + gutter_px)
            };

        let content_y = margin_top_px + header_margin_px;
        let content_w = (width_px - margin_left_px - margin_right_px - gutter_px).max(1.0);
        let content_h =
            (height_px - margin_top_px - header_margin_px - margin_bottom_px - footer_margin_px)
                .max(1.0);

        Self {
            width_px,
            height_px,
            orientation,
            content_rect: RectPx {
                x: content_x,
                y: content_y,
                width: content_w,
                height: content_h,
            },
            margin_left_px,
            margin_right_px,
            margin_top_px,
            margin_bottom_px,
            header_margin_px,
            footer_margin_px,
            gutter_px,
            binding,
        }
    }
}

/// Running header/footer slot kind within a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HeaderFooterSlotKind {
    First,
    Even,
    Odd,
}

/// Content descriptor for a running header or footer slot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaderFooterSlotContent {
    pub id: u64,
    pub label: String,
    pub height_px: f64,
    pub content_hash: u64,
}

impl HeaderFooterSlotContent {
    pub fn new(id: u64, label: impl Into<String>, height_px: f64, content_hash: u64) -> Self {
        Self {
            id,
            label: label.into(),
            height_px: if height_px.is_finite() && height_px > 0.0 {
                height_px
            } else {
                0.0
            },
            content_hash,
        }
    }
}

/// Per-slot inheritance policy for running headers and footers.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub enum HeaderFooterSlotPolicy {
    /// Inherit transitively from the nearest preceding section's corresponding slot.
    #[default]
    LinkToPrevious,
    /// Define new header/footer content for this section (breaking the inheritance chain for
    /// downstream sections that link to this one).
    Override(HeaderFooterSlotContent),
    /// Explicitly clear/suppress this slot for this section and downstream linked sections.
    Suppress,
}

/// Full running header/footer configuration for a section.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SectionHeaderFooterSpec {
    pub different_first_page: bool,
    pub different_odd_even: bool,
    pub header_first: HeaderFooterSlotPolicy,
    pub header_even: HeaderFooterSlotPolicy,
    pub header_odd: HeaderFooterSlotPolicy,
    pub footer_first: HeaderFooterSlotPolicy,
    pub footer_even: HeaderFooterSlotPolicy,
    pub footer_odd: HeaderFooterSlotPolicy,
}

impl SectionHeaderFooterSpec {
    /// All slots linked to the previous section (typical default for sections `>= 1`).
    pub fn all_linked() -> Self {
        Self::default()
    }

    /// Builder setting the default (`Odd`/both) header slot to `Override`.
    pub fn with_default_header(mut self, content: HeaderFooterSlotContent) -> Self {
        self.header_odd = HeaderFooterSlotPolicy::Override(content);
        self
    }

    /// Builder setting the default (`Odd`/both) footer slot to `Override`.
    pub fn with_default_footer(mut self, content: HeaderFooterSlotContent) -> Self {
        self.footer_odd = HeaderFooterSlotPolicy::Override(content);
        self
    }

    /// Builder setting distinct even & odd headers and enabling `different_odd_even`.
    pub fn with_odd_even_headers(
        mut self,
        odd: HeaderFooterSlotPolicy,
        even: HeaderFooterSlotPolicy,
    ) -> Self {
        self.different_odd_even = true;
        self.header_odd = odd;
        self.header_even = even;
        self
    }

    /// Builder setting a distinct first-page header and enabling `different_first_page`.
    pub fn with_first_page_header(mut self, first: HeaderFooterSlotPolicy) -> Self {
        self.different_first_page = true;
        self.header_first = first;
        self
    }
}

/// Resolved header or footer slot after evaluating `link_to_previous` inheritance chains.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResolvedHeaderFooterSlot {
    /// Active content, or `None` if suppressed or uninitialized.
    pub content: Option<HeaderFooterSlotContent>,
    /// Section index that originally authored this slot's state (`Override` or `Suppress`).
    pub source_section_idx: Option<usize>,
    /// `true` if this section inherited the slot via `LinkToPrevious`.
    pub inherited: bool,
}

/// Fully resolved running header/footer table for a single section.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ResolvedSectionFurniture {
    pub section_idx: usize,
    pub different_first_page: bool,
    pub different_odd_even: bool,
    pub header_first: ResolvedHeaderFooterSlot,
    pub header_even: ResolvedHeaderFooterSlot,
    pub header_odd: ResolvedHeaderFooterSlot,
    pub footer_first: ResolvedHeaderFooterSlot,
    pub footer_even: ResolvedHeaderFooterSlot,
    pub footer_odd: ResolvedHeaderFooterSlot,
    pub page_hiding: PageHidingFlags,
}

impl ResolvedSectionFurniture {
    /// Select the active running header for a page inside this section, honoring
    /// `different_first_page`, `different_odd_even`, and `PageHidingFlags::hide_header`.
    pub fn active_header_for_page(
        &self,
        page_in_section: usize,
        logical_page_number: u32,
    ) -> Option<&ResolvedHeaderFooterSlot> {
        if self.page_hiding.hide_header {
            return None;
        }
        let slot = if self.different_first_page && page_in_section == 0 {
            &self.header_first
        } else if self.different_odd_even && logical_page_number.is_multiple_of(2) {
            &self.header_even
        } else {
            &self.header_odd
        };
        slot.content.as_ref().map(|_| slot)
    }

    /// Select the active running footer for a page inside this section, honoring
    /// `different_first_page`, `different_odd_even`, and `PageHidingFlags::hide_footer`.
    pub fn active_footer_for_page(
        &self,
        page_in_section: usize,
        logical_page_number: u32,
    ) -> Option<&ResolvedHeaderFooterSlot> {
        if self.page_hiding.hide_footer {
            return None;
        }
        let slot = if self.different_first_page && page_in_section == 0 {
            &self.footer_first
        } else if self.different_odd_even && logical_page_number.is_multiple_of(2) {
            &self.footer_even
        } else {
            &self.footer_odd
        };
        slot.content.as_ref().map(|_| slot)
    }
}

/// Page numbering policy for a section (reset + format + optional affix).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageNumberingPolicy {
    /// `Some(start)` resets page numbering to `start`; `None` continues sequentially.
    pub restart_at: Option<u32>,
    /// Numeral format (`Digit`, `LowerRoman`, `UpperRoman`, `UpperAlpha`, `HangulSyllable`, etc.).
    pub format: NumberFormat,
    /// Optional prefix (e.g. `"A-"` for appendix pages).
    pub prefix: String,
    /// Optional suffix (e.g. `" 쪽"`).
    pub suffix: String,
    /// Optional user symbol for `NumberFormat::UserChar`.
    pub user_char: Option<char>,
}

impl Default for PageNumberingPolicy {
    fn default() -> Self {
        Self {
            restart_at: None,
            format: NumberFormat::Digit,
            prefix: String::new(),
            suffix: String::new(),
            user_char: None,
        }
    }
}

impl PageNumberingPolicy {
    /// Continue numbering sequentially with the specified [`NumberFormat`].
    pub fn continue_with(format: NumberFormat) -> Self {
        Self {
            restart_at: None,
            format,
            ..Self::default()
        }
    }

    /// Reset numbering to `start` using the specified [`NumberFormat`].
    pub fn restart(start: u32, format: NumberFormat) -> Self {
        Self {
            restart_at: Some(start.max(1)),
            format,
            ..Self::default()
        }
    }

    /// Format a 1-based logical page number using this policy.
    pub fn format_page_number(&self, page_number: u32) -> String {
        let core = self.format.format_number(page_number, self.user_char);
        if self.prefix.is_empty() && self.suffix.is_empty() {
            core
        } else {
            format!("{}{}{}", self.prefix, core, self.suffix)
        }
    }
}

/// Complete specification of a section entering the transition state machine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionTransitionSpec {
    pub section_idx: usize,
    pub break_kind: SectionBreakKind,
    pub page_def: PageDef,
    pub binding: PageBinding,
    pub page_hiding: PageHidingFlags,
    pub header_footer: SectionHeaderFooterSpec,
    pub numbering: PageNumberingPolicy,
    /// Suppress running headers/footers/page numbers on synthetic blank filler pages
    /// inserted by `EvenPage`/`OddPage` breaks (default `true`).
    pub suppress_furniture_on_blank_filler: bool,
}

impl SectionTransitionSpec {
    pub fn new(section_idx: usize, break_kind: SectionBreakKind) -> Self {
        Self {
            section_idx,
            break_kind,
            page_def: PageDef::default(),
            binding: PageBinding::SingleSided,
            page_hiding: PageHidingFlags::default(),
            header_footer: SectionHeaderFooterSpec::default(),
            numbering: PageNumberingPolicy::default(),
            suppress_furniture_on_blank_filler: true,
        }
    }
}

/// Synthetic blank filler page inserted to satisfy `EvenPage` or `OddPage` section parity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlankFillerPage {
    pub physical_page_index: usize,
    pub logical_page_number: u32,
    pub formatted_page_number: String,
    pub metrics: ResolvedPageMetrics,
    pub inserted_before_section: usize,
    pub reason: SectionBreakKind,
    pub suppress_furniture: bool,
}

/// Exact page-break outcome produced when entering a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TransitionBreakOutcome {
    /// Continuous section stayed inline on the current physical page.
    StayedOnCurrentPage,
    /// Section started on a fresh page (with `promoted_from_continuous == true` when a
    /// `Continuous` break was forced onto a new page by an orientation or geometry change).
    StartedNewPage { promoted_from_continuous: bool },
    /// Section started on a fresh page after inserting 1 synthetic blank filler page for parity.
    StartedNewPageWithBlankFiller,
}

/// Full outcome emitted by [`SectionTransitionMachine::begin_section`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SectionTransitionOutcome {
    pub section_idx: usize,
    pub start_physical_page_index: usize,
    pub start_logical_page_number: u32,
    pub formatted_start_page_number: String,
    pub break_outcome: TransitionBreakOutcome,
    pub orientation_changed: bool,
    pub previous_orientation: Option<PageOrientation>,
    pub new_orientation: PageOrientation,
    pub page_geometry_changed: bool,
    pub numbering_reset: bool,
    pub number_format_changed: bool,
    pub blank_filler_page: Option<BlankFillerPage>,
    pub metrics: ResolvedPageMetrics,
    pub furniture: ResolvedSectionFurniture,
    pub numbering: PageNumberingPolicy,
}

/// Resolve a single header/footer slot against its previous section's resolved slot.
fn resolve_slot(
    section_idx: usize,
    policy: &HeaderFooterSlotPolicy,
    previous: Option<&ResolvedHeaderFooterSlot>,
) -> ResolvedHeaderFooterSlot {
    match policy {
        HeaderFooterSlotPolicy::LinkToPrevious => match previous {
            Some(prev) => ResolvedHeaderFooterSlot {
                content: prev.content.clone(),
                source_section_idx: prev.source_section_idx,
                inherited: prev.content.is_some() || prev.source_section_idx.is_some(),
            },
            None => ResolvedHeaderFooterSlot {
                content: None,
                source_section_idx: None,
                inherited: false,
            },
        },
        HeaderFooterSlotPolicy::Override(content) => ResolvedHeaderFooterSlot {
            content: Some(content.clone()),
            source_section_idx: Some(section_idx),
            inherited: false,
        },
        HeaderFooterSlotPolicy::Suppress => ResolvedHeaderFooterSlot {
            content: None,
            source_section_idx: Some(section_idx),
            inherited: false,
        },
    }
}

/// Pure function resolving the full `link_to_previous` header/footer inheritance chain across
/// an ordered slice of [`SectionTransitionSpec`]s.
pub fn resolve_header_footer_chain(
    specs: &[SectionTransitionSpec],
) -> Vec<ResolvedSectionFurniture> {
    let mut resolved: Vec<ResolvedSectionFurniture> = Vec::with_capacity(specs.len());
    for spec in specs {
        let prev = resolved.last();
        let hf = &spec.header_footer;
        let current = ResolvedSectionFurniture {
            section_idx: spec.section_idx,
            different_first_page: hf.different_first_page,
            different_odd_even: hf.different_odd_even,
            header_first: resolve_slot(
                spec.section_idx,
                &hf.header_first,
                prev.map(|p| &p.header_first),
            ),
            header_even: resolve_slot(
                spec.section_idx,
                &hf.header_even,
                prev.map(|p| &p.header_even),
            ),
            header_odd: resolve_slot(
                spec.section_idx,
                &hf.header_odd,
                prev.map(|p| &p.header_odd),
            ),
            footer_first: resolve_slot(
                spec.section_idx,
                &hf.footer_first,
                prev.map(|p| &p.footer_first),
            ),
            footer_even: resolve_slot(
                spec.section_idx,
                &hf.footer_even,
                prev.map(|p| &p.footer_even),
            ),
            footer_odd: resolve_slot(
                spec.section_idx,
                &hf.footer_odd,
                prev.map(|p| &p.footer_odd),
            ),
            page_hiding: spec.page_hiding,
        };
        resolved.push(current);
    }
    resolved
}

/// Check whether two [`PageDef`]s can share a physical page in a `Continuous` section break.
#[inline]
fn page_geometry_compatible_for_continuous(a: &PageDef, b: &PageDef) -> bool {
    a.effective_width() == b.effective_width()
        && a.effective_height() == b.effective_height()
        && a.landscape == b.landscape
        && a.margins == b.margins
        && a.header_margin == b.header_margin
        && a.footer_margin == b.footer_margin
        && a.gutter == b.gutter
}

/// Deterministic section transition state machine tracking pagination parity, orientation
/// switches, running header/footer inheritance, and page-numbering resets/format switches.
#[derive(Debug, Clone)]
pub struct SectionTransitionMachine {
    parity_basis: ParityBasis,
    started: bool,
    /// Current 0-based physical page index (of the active page being laid out).
    current_physical_page: usize,
    /// Current 1-based logical page number on `current_physical_page`.
    current_logical_page_number: u32,
    active_page_def: Option<PageDef>,
    active_binding: PageBinding,
    active_orientation: Option<PageOrientation>,
    active_numbering: PageNumberingPolicy,
    last_furniture: Option<ResolvedSectionFurniture>,
    total_blank_pages_inserted: usize,
}

impl Default for SectionTransitionMachine {
    fn default() -> Self {
        Self::new(ParityBasis::PhysicalSheet)
    }
}

impl SectionTransitionMachine {
    /// Create a fresh transition state machine with the chosen parity basis.
    pub fn new(parity_basis: ParityBasis) -> Self {
        Self {
            parity_basis,
            started: false,
            current_physical_page: 0,
            current_logical_page_number: 1,
            active_page_def: None,
            active_binding: PageBinding::SingleSided,
            active_orientation: None,
            active_numbering: PageNumberingPolicy::default(),
            last_furniture: None,
            total_blank_pages_inserted: 0,
        }
    }

    #[inline]
    pub const fn current_physical_page_index(&self) -> usize {
        self.current_physical_page
    }

    #[inline]
    pub const fn current_logical_page_number(&self) -> u32 {
        self.current_logical_page_number
    }

    #[inline]
    pub const fn total_blank_pages_inserted(&self) -> usize {
        self.total_blank_pages_inserted
    }

    #[inline]
    pub fn active_numbering(&self) -> &PageNumberingPolicy {
        &self.active_numbering
    }

    /// Advance the machine after a section consumes `additional_pages` extra pages beyond its
    /// starting page (e.g. if a section spans 3 pages total, call `advance_pages_in_section(2)`).
    pub fn advance_pages_in_section(&mut self, additional_pages: usize) {
        if !self.started || additional_pages == 0 {
            return;
        }
        self.current_physical_page = self.current_physical_page.saturating_add(additional_pages);
        self.current_logical_page_number = self
            .current_logical_page_number
            .saturating_add(additional_pages as u32);
    }

    /// Check whether candidate `(physical_page_index, logical_page_number)` matches `target_even`.
    fn parity_matches(&self, physical_idx: usize, logical_num: u32, want_even: bool) -> bool {
        let num = match self.parity_basis {
            ParityBasis::PhysicalSheet => (physical_idx + 1) as u32,
            ParityBasis::LogicalPageNumber => logical_num,
        };
        num.is_multiple_of(2) == want_even
    }

    /// Transition into the next document section and return its complete resolved geometry,
    /// blank filler page (if any), header/footer inheritance state, and page numbering.
    pub fn begin_section(&mut self, spec: &SectionTransitionSpec) -> SectionTransitionOutcome {
        let prev_orientation = self.active_orientation;
        let new_orientation = PageOrientation::from_page_def(&spec.page_def);
        let orientation_changed = prev_orientation.is_some_and(|prev| prev != new_orientation);

        let page_geometry_changed = match self.active_page_def {
            Some(prev_pd) => {
                !page_geometry_compatible_for_continuous(&prev_pd, &spec.page_def)
                    || self.active_binding != spec.binding
            }
            None => false,
        };

        // Resolve running header/footer inheritance chain from `self.last_furniture`.
        let prev_f = self.last_furniture.as_ref();
        let hf = &spec.header_footer;
        let furniture = ResolvedSectionFurniture {
            section_idx: spec.section_idx,
            different_first_page: hf.different_first_page,
            different_odd_even: hf.different_odd_even,
            header_first: resolve_slot(
                spec.section_idx,
                &hf.header_first,
                prev_f.map(|p| &p.header_first),
            ),
            header_even: resolve_slot(
                spec.section_idx,
                &hf.header_even,
                prev_f.map(|p| &p.header_even),
            ),
            header_odd: resolve_slot(
                spec.section_idx,
                &hf.header_odd,
                prev_f.map(|p| &p.header_odd),
            ),
            footer_first: resolve_slot(
                spec.section_idx,
                &hf.footer_first,
                prev_f.map(|p| &p.footer_first),
            ),
            footer_even: resolve_slot(
                spec.section_idx,
                &hf.footer_even,
                prev_f.map(|p| &p.footer_even),
            ),
            footer_odd: resolve_slot(
                spec.section_idx,
                &hf.footer_odd,
                prev_f.map(|p| &p.footer_odd),
            ),
            page_hiding: spec.page_hiding,
        };

        let numbering_reset = spec.numbering.restart_at.is_some();
        let number_format_changed =
            self.started && self.active_numbering.format != spec.numbering.format;

        let mut blank_filler_page: Option<BlankFillerPage> = None;
        let break_outcome: TransitionBreakOutcome;

        if !self.started {
            // First section of the document starts at physical page 0 (sheet #1, odd) unless
            // explicitly requesting `EvenPage`.
            let initial_logical = spec.numbering.restart_at.unwrap_or(1).max(1);
            let mut phys = 0usize;
            let mut logical = initial_logical;

            if matches!(spec.break_kind, SectionBreakKind::EvenPage)
                && !self.parity_matches(phys, logical, true)
            {
                let blank_metrics = ResolvedPageMetrics::from_page_def(
                    &spec.page_def,
                    spec.binding,
                    (phys + 1).is_multiple_of(2),
                );
                let filler_logical = 1u32;
                blank_filler_page = Some(BlankFillerPage {
                    physical_page_index: phys,
                    logical_page_number: filler_logical,
                    formatted_page_number: spec.numbering.format_page_number(filler_logical),
                    metrics: blank_metrics,
                    inserted_before_section: spec.section_idx,
                    reason: SectionBreakKind::EvenPage,
                    suppress_furniture: spec.suppress_furniture_on_blank_filler,
                });
                self.total_blank_pages_inserted += 1;
                phys = 1;
                logical = spec.numbering.restart_at.unwrap_or(2).max(1);
                break_outcome = TransitionBreakOutcome::StartedNewPageWithBlankFiller;
            } else {
                break_outcome = TransitionBreakOutcome::StartedNewPage {
                    promoted_from_continuous: false,
                };
            }

            self.started = true;
            self.current_physical_page = phys;
            self.current_logical_page_number = logical;
        } else {
            // Subsequent section transition.
            match spec.break_kind {
                SectionBreakKind::Continuous if !page_geometry_changed && !orientation_changed => {
                    // Stay on the exact same physical page.
                    if let Some(restart) = spec.numbering.restart_at {
                        self.current_logical_page_number = restart.max(1);
                    }
                    break_outcome = TransitionBreakOutcome::StayedOnCurrentPage;
                }
                SectionBreakKind::Continuous | SectionBreakKind::NextPage => {
                    let promoted = matches!(spec.break_kind, SectionBreakKind::Continuous);
                    self.current_physical_page += 1;
                    self.current_logical_page_number = match spec.numbering.restart_at {
                        Some(restart) => restart.max(1),
                        None => self.current_logical_page_number.saturating_add(1),
                    };
                    break_outcome = TransitionBreakOutcome::StartedNewPage {
                        promoted_from_continuous: promoted,
                    };
                }
                SectionBreakKind::EvenPage | SectionBreakKind::OddPage => {
                    let want_even = matches!(spec.break_kind, SectionBreakKind::EvenPage);
                    let cand_phys = self.current_physical_page + 1;
                    let cand_logical = match spec.numbering.restart_at {
                        Some(restart) => restart.max(1),
                        None => self.current_logical_page_number.saturating_add(1),
                    };

                    if self.parity_matches(cand_phys, cand_logical, want_even) {
                        self.current_physical_page = cand_phys;
                        self.current_logical_page_number = cand_logical;
                        break_outcome = TransitionBreakOutcome::StartedNewPage {
                            promoted_from_continuous: false,
                        };
                    } else {
                        // Insert a synthetic blank filler page on `cand_phys` using the outgoing
                        // section's geometry and numbering, then start the new section on `cand_phys + 1`.
                        let filler_pd = self.active_page_def.unwrap_or(spec.page_def);
                        let filler_logical = self.current_logical_page_number.saturating_add(1);
                        let filler_metrics = ResolvedPageMetrics::from_page_def(
                            &filler_pd,
                            self.active_binding,
                            (cand_phys + 1).is_multiple_of(2),
                        );
                        blank_filler_page = Some(BlankFillerPage {
                            physical_page_index: cand_phys,
                            logical_page_number: filler_logical,
                            formatted_page_number: self
                                .active_numbering
                                .format_page_number(filler_logical),
                            metrics: filler_metrics,
                            inserted_before_section: spec.section_idx,
                            reason: spec.break_kind,
                            suppress_furniture: spec.suppress_furniture_on_blank_filler,
                        });
                        self.total_blank_pages_inserted += 1;

                        self.current_physical_page = cand_phys + 1;
                        self.current_logical_page_number = match spec.numbering.restart_at {
                            Some(restart) => restart.max(1),
                            None => filler_logical.saturating_add(1),
                        };
                        break_outcome = TransitionBreakOutcome::StartedNewPageWithBlankFiller;
                    }
                }
            }
        }

        let is_even_sheet = (self.current_physical_page + 1).is_multiple_of(2);
        let metrics =
            ResolvedPageMetrics::from_page_def(&spec.page_def, spec.binding, is_even_sheet);

        self.active_page_def = Some(spec.page_def);
        self.active_binding = spec.binding;
        self.active_orientation = Some(new_orientation);
        self.active_numbering = spec.numbering.clone();
        self.last_furniture = Some(furniture.clone());

        let formatted_start = spec
            .numbering
            .format_page_number(self.current_logical_page_number);

        SectionTransitionOutcome {
            section_idx: spec.section_idx,
            start_physical_page_index: self.current_physical_page,
            start_logical_page_number: self.current_logical_page_number,
            formatted_start_page_number: formatted_start,
            break_outcome,
            orientation_changed,
            previous_orientation: prev_orientation,
            new_orientation,
            page_geometry_changed,
            numbering_reset,
            number_format_changed,
            blank_filler_page,
            metrics,
            furniture,
            numbering: spec.numbering.clone(),
        }
    }
}
