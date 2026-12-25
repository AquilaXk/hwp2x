//! Hierarchical `/Outlines` Bookmark Tree Compiler, Document Heading Auto-Extractor,
//! and Balanced `/Names /Dests` Name-Tree Engine (ISO 32000-1 §12.3.2–§12.3.3 & §7.9.6).
//!
//! Features:
//! - Doubly-linked `/Outlines` object graph (`/First`, `/Last`, `/Prev`, `/Next`, `/Parent`)
//! - Exact ISO 32000-1 Table 152 & 153 signed `/Count` math (positive for open subtrees,
//!   negative for collapsed subtrees representing descendants that would appear upon opening,
//!   and exact non-negative visible count on the `/Outlines` root)
//! - UTF-16BE BOM (`<FEFF...>`) encoding for Korean/CJK/Unicode bookmark titles
//! - Per-bookmark RGB color (`/C [r g b]`) and bold/italic flags (`/F`)
//! - Auto-extraction from clean-room [`Document`] headings (`Heading1`..`Heading6`, Korean
//!   `개요 1`..`개요 6` / `제목 1`..`제목 6`, `TOC` styles, `ParaShape.heading_kind == Outline`,
//!   and optional large-bold font heuristic)
//! - Balanced `/Names /Dests` name tree with strict byte-lexicographical sorting, `/Limits`,
//!   and O(log N) binary-search lookup & round-trip parser verification.

use super::{
    DEFAULT_A4_HEIGHT_PT, DEFAULT_TREE_LEAF_LIMIT, PdfDestination, PdfRgbColor,
    build_balanced_name_tree, build_page_id_to_index, collect_name_tree_entries,
    encode_pdf_text_bytes, encode_pdf_text_syntax, lookup_name_tree,
};
use crate::error::{Hwp2xError, Result};
use crate::model::{Document, HeadingKind, Paragraph, StyleDef};
use crate::pdf_import::cmap::decode_pdf_text_string;
use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::pdf_pro::{PdfObjectWriter, pdf_escape_literal};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

/// ISO 32000-1 Table 153 outline item style bitmask (`/F`).
///
/// - Bit 1 (value `1`): Italic
/// - Bit 2 (value `2`): Bold
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OutlineStyleFlags(u32);

impl OutlineStyleFlags {
    pub const NORMAL: Self = Self(0);
    pub const ITALIC: Self = Self(1);
    pub const BOLD: Self = Self(2);
    pub const BOLD_ITALIC: Self = Self(3);

    /// Construct from `(bold, italic)` booleans.
    pub const fn from_flags(bold: bool, italic: bool) -> Self {
        let mut bits = 0u32;
        if italic {
            bits |= 1;
        }
        if bold {
            bits |= 2;
        }
        Self(bits)
    }

    /// Construct from a raw PDF `/F` integer (masking to valid ISO 32000-1 bits `0..=3`).
    pub const fn from_raw(bits: u32) -> Self {
        Self(bits & 0x03)
    }

    /// Raw PDF `/F` integer value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn is_italic(self) -> bool {
        (self.0 & 1) != 0
    }

    pub const fn is_bold(self) -> bool {
        (self.0 & 2) != 0
    }

    pub const fn is_normal(self) -> bool {
        self.0 == 0
    }

    pub const fn with_bold(self, bold: bool) -> Self {
        if bold {
            Self(self.0 | 2)
        } else {
            Self(self.0 & !2)
        }
    }

    pub const fn with_italic(self, italic: bool) -> Self {
        if italic {
            Self(self.0 | 1)
        } else {
            Self(self.0 & !1)
        }
    }
}

/// Target destination or action executed when an outline bookmark item is activated.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum OutlineAction {
    /// Explicit or named PDF destination emitted via `/Dest`.
    Destination(PdfDestination),
    /// Named destination lookup string emitted via `/Dest (...)` (or UTF-16BE hex).
    NamedDest(String),
    /// External URI action emitted via `/A << /Type /Action /S /URI /URI (...) >>`.
    Uri(String),
    /// Remote cross-document go-to action emitted via `/A << /Type /Action /S /GoToR ... >>`.
    GoToRemote {
        file: String,
        page_index: Option<usize>,
        named_dest: Option<String>,
        new_window: Option<bool>,
    },
    /// Bookmark with no action (pure structural section grouping folder).
    #[default]
    None,
}

/// A single node in the hierarchical `/Outlines` bookmark tree.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutlineNode {
    /// Optional stable logical identifier (for diagnostics or linking to named destinations).
    pub id: String,
    /// Bookmark display title (full Unicode / Korean / CJK supported via UTF-16BE BOM).
    pub title: String,
    /// Target destination or action when clicked.
    pub target: OutlineAction,
    /// Optional RGB bookmark text color (`/C [r g b]`).
    pub color: Option<PdfRgbColor>,
    /// Bold / italic style bitmask (`/F`).
    pub style: OutlineStyleFlags,
    /// Whether child bookmarks are expanded (`true` → positive `/Count`) or collapsed
    /// (`false` → negative `/Count`).
    pub initially_open: bool,
    /// Force UTF-16BE BOM encoding even for pure ASCII titles.
    pub force_utf16be: bool,
    /// Ordered child bookmarks.
    pub children: Vec<OutlineNode>,
}

impl OutlineNode {
    /// Create a new expanded bookmark node pointing to a [`PdfDestination`].
    pub fn new(title: impl Into<String>, dest: PdfDestination) -> Self {
        Self {
            id: String::new(),
            title: title.into(),
            target: OutlineAction::Destination(dest),
            color: None,
            style: OutlineStyleFlags::NORMAL,
            initially_open: true,
            force_utf16be: false,
            children: Vec::new(),
        }
    }

    /// Create a bookmark node pointing to a named destination in `/Names /Dests`.
    pub fn to_named(title: impl Into<String>, dest_name: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            title: title.into(),
            target: OutlineAction::NamedDest(dest_name.into()),
            color: None,
            style: OutlineStyleFlags::NORMAL,
            initially_open: true,
            force_utf16be: false,
            children: Vec::new(),
        }
    }

    /// Create a bookmark node targeting an external URI.
    pub fn to_uri(title: impl Into<String>, uri: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            title: title.into(),
            target: OutlineAction::Uri(uri.into()),
            color: None,
            style: OutlineStyleFlags::NORMAL,
            initially_open: true,
            force_utf16be: false,
            children: Vec::new(),
        }
    }

    /// Create a structural grouping bookmark with no jump action.
    pub fn folder(title: impl Into<String>) -> Self {
        Self {
            id: String::new(),
            title: title.into(),
            target: OutlineAction::None,
            color: None,
            style: OutlineStyleFlags::BOLD,
            initially_open: true,
            force_utf16be: false,
            children: Vec::new(),
        }
    }

    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = id.into();
        self
    }

    pub fn with_color(mut self, color: PdfRgbColor) -> Self {
        self.color = Some(color);
        self
    }

    pub fn with_style(mut self, style: OutlineStyleFlags) -> Self {
        self.style = style;
        self
    }

    pub fn with_bold(mut self, bold: bool) -> Self {
        self.style = self.style.with_bold(bold);
        self
    }

    pub fn with_italic(mut self, italic: bool) -> Self {
        self.style = self.style.with_italic(italic);
        self
    }

    pub fn expanded(mut self) -> Self {
        self.initially_open = true;
        self
    }

    pub fn collapsed(mut self) -> Self {
        self.initially_open = false;
        self
    }

    pub fn with_force_utf16be(mut self, force: bool) -> Self {
        self.force_utf16be = force;
        self
    }

    pub fn add_child(mut self, child: OutlineNode) -> Self {
        self.children.push(child);
        self
    }

    pub fn push_child(&mut self, child: OutlineNode) {
        self.children.push(child);
    }

    pub fn add_children<I: IntoIterator<Item = OutlineNode>>(mut self, iter: I) -> Self {
        self.children.extend(iter);
        self
    }

    /// Total number of descendant nodes (regardless of open/collapsed state).
    pub fn total_descendants(&self) -> usize {
        self.children
            .iter()
            .map(|c| 1 + c.total_descendants())
            .sum()
    }

    /// Number of descendants that are visible when THIS node is open (ISO 32000-1 Table 153).
    ///
    /// Each immediate child contributes `1`, plus—only if that child is itself open—that
    /// child's `visible_descendants_when_open()`. Closed children hide their own descendants.
    pub fn visible_descendants_when_open(&self) -> usize {
        let mut total = 0usize;
        for child in &self.children {
            total += 1;
            if child.initially_open {
                total += child.visible_descendants_when_open();
            }
        }
        total
    }

    /// Number of descendants currently visible in the viewer (0 if this node is collapsed).
    pub fn visible_descendants_now(&self) -> usize {
        if self.initially_open {
            self.visible_descendants_when_open()
        } else {
            0
        }
    }

    /// Exact ISO 32000-1 Table 153 signed `/Count` for this outline item.
    ///
    /// - Returns `None` if this item has no children (leaf node).
    /// - Returns `Some(+k)` if open, where `k = visible_descendants_when_open()`.
    /// - Returns `Some(-k)` if closed, where `k = visible_descendants_when_open()` (i.e. the
    ///   number of descendants that WOULD become visible if this item were opened).
    pub fn signed_count(&self) -> Option<i64> {
        if self.children.is_empty() {
            return None;
        }
        let count = self.visible_descendants_when_open() as i64;
        if self.initially_open {
            Some(count)
        } else {
            Some(-count)
        }
    }

    /// Maximum depth of this subtree (`1` for a leaf).
    pub fn max_depth(&self) -> usize {
        if self.children.is_empty() {
            1
        } else {
            1 + self.children.iter().map(Self::max_depth).max().unwrap_or(0)
        }
    }

    /// Collapse all nodes whose 1-based depth is `>= max_open_depth` (e.g., `max_open_depth = 1`
    /// keeps top-level open and collapses level-2+ nodes that have children).
    pub fn collapse_beyond_depth(&mut self, current_depth: usize, max_open_depth: usize) {
        if current_depth > max_open_depth && !self.children.is_empty() {
            self.initially_open = false;
        }
        for child in &mut self.children {
            child.collapse_beyond_depth(current_depth + 1, max_open_depth);
        }
    }

    /// Expand this node and all descendants recursively.
    pub fn expand_all(&mut self) {
        self.initially_open = true;
        for child in &mut self.children {
            child.expand_all();
        }
    }

    /// Collapse this node and all descendants with children recursively.
    pub fn collapse_all(&mut self) {
        if !self.children.is_empty() {
            self.initially_open = false;
        }
        for child in &mut self.children {
            child.collapse_all();
        }
    }
}

/// Validation issue detected on an [`OutlineTree`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutlineValidationIssue {
    pub path: String,
    pub message: String,
}

/// Result of emitting an [`OutlineTree`] into a [`PdfObjectWriter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutlineEmission {
    /// Indirect object ID of the `/Type /Outlines` root dictionary.
    pub root_id: u32,
    /// Total number of outline item dictionaries emitted (excluding root).
    pub item_count: usize,
    /// Exact visible item count written to the root `/Count`.
    pub visible_count: usize,
    /// Maximum hierarchy depth emitted.
    pub max_depth: usize,
    /// All emitted outline item object IDs in DFS pre-order.
    pub item_ids: Vec<u32>,
}

/// Complete hierarchical `/Outlines` bookmark tree container.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutlineTree {
    pub roots: Vec<OutlineNode>,
}

impl OutlineTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_roots(roots: Vec<OutlineNode>) -> Self {
        Self { roots }
    }

    pub fn push_root(&mut self, node: OutlineNode) {
        self.roots.push(node);
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Total number of bookmark items across all levels.
    pub fn total_item_count(&self) -> usize {
        self.roots.iter().map(|r| 1 + r.total_descendants()).sum()
    }

    /// Exact ISO 32000-1 Table 152 `/Count` for the `/Outlines` root dictionary:
    /// total number of currently visible outline items at all levels (always non-negative).
    pub fn visible_root_count(&self) -> usize {
        self.roots
            .iter()
            .map(|r| 1 + r.visible_descendants_now())
            .sum()
    }

    /// Maximum depth of the outline hierarchy (`0` when empty).
    pub fn max_depth(&self) -> usize {
        self.roots
            .iter()
            .map(OutlineNode::max_depth)
            .max()
            .unwrap_or(0)
    }

    /// Collapse every bookmark with children at 1-based depth `> max_open_depth`.
    pub fn collapse_beyond_depth(&mut self, max_open_depth: usize) {
        for root in &mut self.roots {
            root.collapse_beyond_depth(1, max_open_depth);
        }
    }

    /// Expand every bookmark in the tree.
    pub fn expand_all(&mut self) {
        for root in &mut self.roots {
            root.expand_all();
        }
    }

    /// Collapse every bookmark with children in the tree.
    pub fn collapse_all(&mut self) {
        for root in &mut self.roots {
            root.collapse_all();
        }
    }

    /// Validate all bookmark titles, explicit destinations, and optional named destination references.
    pub fn validate(
        &self,
        page_count: usize,
        named_dests: Option<&NamedDestRegistry>,
    ) -> Vec<OutlineValidationIssue> {
        let mut issues = Vec::new();
        for (idx, root) in self.roots.iter().enumerate() {
            validate_outline_node(
                root,
                &format!("[{idx}]"),
                page_count,
                named_dests,
                &mut issues,
            );
        }
        issues
    }

    /// Emit the complete `/Outlines` doubly-linked tree into `writer`.
    ///
    /// Returns `Ok(None)` when the tree is empty.
    pub fn emit(
        &self,
        writer: &mut PdfObjectWriter,
        page_ids: &[u32],
    ) -> Result<Option<OutlineEmission>> {
        if self.roots.is_empty() {
            return Ok(None);
        }

        let root_id = writer.reserve();
        let mut item_ids = Vec::with_capacity(self.total_item_count());

        // Pass 1: Reserve deterministic DFS pre-order indirect object IDs for every node.
        let id_tree = reserve_outline_ids(&self.roots, writer, &mut item_ids);

        // Pass 2: Emit every outline item with exact doubly-linked /First /Last /Prev /Next /Parent /Count.
        emit_outline_siblings(&self.roots, &id_tree, root_id, writer, page_ids)?;

        // Pass 3: Emit the `/Type /Outlines` root dictionary.
        let first_id = id_tree[0].obj_id;
        let last_id = id_tree[id_tree.len() - 1].obj_id;
        let visible_count = self.visible_root_count();

        let root_dict = format!(
            "<< /Type /Outlines /First {first_id} 0 R /Last {last_id} 0 R /Count {visible_count} >>"
        );
        writer.set(root_id, root_dict.into_bytes());

        Ok(Some(OutlineEmission {
            root_id,
            item_count: item_ids.len(),
            visible_count,
            max_depth: self.max_depth(),
            item_ids,
        }))
    }
}

struct ReservedOutlineId {
    obj_id: u32,
    children: Vec<ReservedOutlineId>,
}

fn reserve_outline_ids(
    nodes: &[OutlineNode],
    writer: &mut PdfObjectWriter,
    flat_ids: &mut Vec<u32>,
) -> Vec<ReservedOutlineId> {
    nodes
        .iter()
        .map(|node| {
            let obj_id = writer.reserve();
            flat_ids.push(obj_id);
            let children = reserve_outline_ids(&node.children, writer, flat_ids);
            ReservedOutlineId { obj_id, children }
        })
        .collect()
}

fn emit_outline_siblings(
    nodes: &[OutlineNode],
    ids: &[ReservedOutlineId],
    parent_id: u32,
    writer: &mut PdfObjectWriter,
    page_ids: &[u32],
) -> Result<()> {
    for (idx, (node, rid)) in nodes.iter().zip(ids.iter()).enumerate() {
        let prev_id = if idx > 0 {
            Some(ids[idx - 1].obj_id)
        } else {
            None
        };
        let next_id = if idx + 1 < ids.len() {
            Some(ids[idx + 1].obj_id)
        } else {
            None
        };

        let mut dict = String::with_capacity(256);
        dict.push_str("<< /Title ");
        dict.push_str(&encode_pdf_text_syntax(&node.title, node.force_utf16be));
        let _ = write!(dict, " /Parent {parent_id} 0 R");

        if let Some(prev) = prev_id {
            let _ = write!(dict, " /Prev {prev} 0 R");
        }
        if let Some(next) = next_id {
            let _ = write!(dict, " /Next {next} 0 R");
        }
        if !rid.children.is_empty() {
            let first_c = rid.children[0].obj_id;
            let last_c = rid.children[rid.children.len() - 1].obj_id;
            let _ = write!(dict, " /First {first_c} 0 R /Last {last_c} 0 R");
            if let Some(signed_cnt) = node.signed_count() {
                let _ = write!(dict, " /Count {signed_cnt}");
            }
        }

        match &node.target {
            OutlineAction::Destination(dest) => {
                let dest_syntax = dest.to_pdf_syntax(page_ids)?;
                let _ = write!(dict, " /Dest {dest_syntax}");
            }
            OutlineAction::NamedDest(name) => {
                if name.is_empty() {
                    return Err(Hwp2xError::InvalidFormat(format!(
                        "Outline node '{}' has empty named destination",
                        node.title
                    )));
                }
                let _ = write!(dict, " /Dest {}", encode_pdf_text_syntax(name, false));
            }
            OutlineAction::Uri(uri) => {
                let sanitized = super::links_actions::sanitize_uri(uri)?;
                let _ = write!(
                    dict,
                    " /A << /Type /Action /S /URI /URI {} >>",
                    pdf_escape_literal(&sanitized.normalized)
                );
            }
            OutlineAction::GoToRemote {
                file,
                page_index,
                named_dest,
                new_window,
            } => {
                let mut act = format!(
                    "<< /Type /Action /S /GoToR /F {}",
                    encode_pdf_text_syntax(file, false)
                );
                if let Some(nd) = named_dest {
                    let _ = write!(act, " /D {}", encode_pdf_text_syntax(nd, false));
                } else {
                    let p = page_index.unwrap_or(0);
                    let _ = write!(act, " /D [{p} /Fit]");
                }
                if let Some(nw) = new_window {
                    let _ = write!(act, " /NewWindow {}", if *nw { "true" } else { "false" });
                }
                act.push_str(" >>");
                let _ = write!(dict, " /A {act}");
            }
            OutlineAction::None => {}
        }

        if let Some(color) = node.color {
            let _ = write!(dict, " /C {}", color.to_pdf_syntax());
        }
        if !node.style.is_normal() {
            let _ = write!(dict, " /F {}", node.style.bits());
        }
        dict.push_str(" >>");

        writer.set(rid.obj_id, dict.into_bytes());

        if !node.children.is_empty() {
            emit_outline_siblings(&node.children, &rid.children, rid.obj_id, writer, page_ids)?;
        }
    }
    Ok(())
}

fn validate_outline_node(
    node: &OutlineNode,
    path: &str,
    page_count: usize,
    named_dests: Option<&NamedDestRegistry>,
    issues: &mut Vec<OutlineValidationIssue>,
) {
    if node.title.trim().is_empty() {
        issues.push(OutlineValidationIssue {
            path: path.to_string(),
            message: "Outline bookmark has empty title".to_string(),
        });
    }
    match &node.target {
        OutlineAction::Destination(dest) => {
            if let Err(e) = dest.validate(page_count) {
                issues.push(OutlineValidationIssue {
                    path: path.to_string(),
                    message: format!("Invalid destination: {e}"),
                });
            }
            if let PdfDestination::Named(name) = dest
                && let Some(reg) = named_dests
                && !reg.contains(name)
            {
                issues.push(OutlineValidationIssue {
                    path: path.to_string(),
                    message: format!(
                        "Named destination '{name}' is not registered in /Names /Dests"
                    ),
                });
            }
        }
        OutlineAction::NamedDest(name) => {
            if name.is_empty() {
                issues.push(OutlineValidationIssue {
                    path: path.to_string(),
                    message: "Named destination string is empty".to_string(),
                });
            } else if let Some(reg) = named_dests
                && !reg.contains(name)
            {
                issues.push(OutlineValidationIssue {
                    path: path.to_string(),
                    message: format!(
                        "Named destination '{name}' is not registered in /Names /Dests"
                    ),
                });
            }
        }
        OutlineAction::Uri(uri) => {
            if let Err(e) = super::links_actions::sanitize_uri(uri) {
                issues.push(OutlineValidationIssue {
                    path: path.to_string(),
                    message: format!("Invalid bookmark URI: {e}"),
                });
            }
        }
        OutlineAction::GoToRemote { file, .. } => {
            if file.trim().is_empty() {
                issues.push(OutlineValidationIssue {
                    path: path.to_string(),
                    message: "GoToRemote bookmark has empty target filename".to_string(),
                });
            }
        }
        OutlineAction::None => {}
    }

    for (i, child) in node.children.iter().enumerate() {
        validate_outline_node(
            child,
            &format!("{path}/{i}"),
            page_count,
            named_dests,
            issues,
        );
    }
}

// ============================================================================
// Auto-Extraction of Outlines & Named Destinations from Clean-Room Document IR
// ============================================================================

/// Visual styling applied to extracted bookmarks at a specific heading level (1..=6).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeadingLevelStyle {
    pub color: Option<PdfRgbColor>,
    pub style: OutlineStyleFlags,
}

impl Default for HeadingLevelStyle {
    fn default() -> Self {
        Self {
            color: None,
            style: OutlineStyleFlags::NORMAL,
        }
    }
}

/// Optional layout mapping providing exact `(page_index, y_top_pt)` coordinates for each
/// `(section_index, paragraph_index)` heading in a [`Document`].
#[derive(Debug, Clone, Default)]
pub struct HeadingPageMap {
    /// Map `(section_idx, para_idx)` → `(page_index_0_based, top_y_pt_from_bottom)`.
    pub entries: HashMap<(usize, usize), (usize, f64)>,
}

impl HeadingPageMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, section_idx: usize, para_idx: usize, page_index: usize, top_pt: f64) {
        self.entries
            .insert((section_idx, para_idx), (page_index, top_pt));
    }

    pub fn get(&self, section_idx: usize, para_idx: usize) -> Option<(usize, f64)> {
        self.entries.get(&(section_idx, para_idx)).copied()
    }
}

/// Configuration for automatic heading & TOC bookmark extraction from a [`Document`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutlineExtractConfig {
    /// Maximum heading depth to extract (`1..=6`, default `6`).
    pub max_level: u8,
    /// Bookmark levels deeper than this are initially collapsed (`initially_open = false`).
    pub max_open_depth: usize,
    /// Include TOC-styled paragraphs (`TOC 1`..`TOC 6`, `목차 1`..`목차 6`).
    pub include_toc_styles: bool,
    /// Enable fallback font-size heuristic for bold paragraphs larger than `heuristic_min_pt`.
    pub enable_font_size_heuristic: bool,
    /// Minimum font size in points for bold fallback heading detection (default `15.0pt`).
    pub heuristic_min_pt: f64,
    /// Register a named destination in `/Names /Dests` for every extracted heading.
    pub register_named_destinations: bool,
    /// Have outline items point to the registered named destination string rather than inline explicit dest.
    pub link_via_named_destinations: bool,
    /// Maximum character length for bookmark titles (longer titles are truncated cleanly with `…`).
    pub max_title_chars: usize,
    /// Per-level (`level 1..=6` at indices `0..6`) visual bookmark styles.
    pub level_styles: [HeadingLevelStyle; 6],
}

impl Default for OutlineExtractConfig {
    fn default() -> Self {
        Self {
            max_level: 6,
            max_open_depth: 2,
            include_toc_styles: true,
            enable_font_size_heuristic: true,
            heuristic_min_pt: 15.0,
            register_named_destinations: true,
            link_via_named_destinations: false,
            max_title_chars: 140,
            level_styles: [
                HeadingLevelStyle {
                    color: Some(PdfRgbColor::NAVY),
                    style: OutlineStyleFlags::BOLD,
                },
                HeadingLevelStyle {
                    color: Some(PdfRgbColor::SLATE),
                    style: OutlineStyleFlags::BOLD,
                },
                HeadingLevelStyle {
                    color: Some(PdfRgbColor::FOREST),
                    style: OutlineStyleFlags::NORMAL,
                },
                HeadingLevelStyle {
                    color: None,
                    style: OutlineStyleFlags::ITALIC,
                },
                HeadingLevelStyle {
                    color: None,
                    style: OutlineStyleFlags::NORMAL,
                },
                HeadingLevelStyle {
                    color: None,
                    style: OutlineStyleFlags::NORMAL,
                },
            ],
        }
    }
}

/// Extracted flat heading record before hierarchical tree assembly.
#[derive(Debug, Clone)]
struct ExtractedHeading {
    level: u8,
    title: String,
    page_index: usize,
    top_pt: Option<f64>,
    dest_name: String,
}

/// Automatically extract a hierarchical [`OutlineTree`] and matching [`NamedDestRegistry`] from a
/// clean-room [`Document`], recognizing `Heading1`..`Heading6`, Korean `개요 1`..`개요 6` /
/// `제목 1`..`제목 6`, `TOC` styles, `ParaShape.heading_kind == Outline`, and optional large-bold
/// title heuristics.
pub fn extract_outlines_from_document(
    doc: &Document,
    page_map: Option<&HeadingPageMap>,
    config: &OutlineExtractConfig,
) -> (OutlineTree, NamedDestRegistry) {
    let mut flat: Vec<ExtractedHeading> = Vec::new();
    let mut used_dest_names: HashSet<String> = HashSet::new();
    let mut current_estimated_page: usize = 0;

    for (sec_idx, section) in doc.sections.iter().enumerate() {
        if sec_idx > 0 {
            current_estimated_page += 1;
        }
        for (para_idx, para) in section.paragraphs.iter().enumerate() {
            if para.page_break && para_idx > 0 {
                current_estimated_page += 1;
            }
            let Some(level) = detect_paragraph_heading_level(doc, para, config) else {
                continue;
            };
            if level == 0 || level > config.max_level {
                continue;
            }
            let raw_text = para.plain_text();
            let trimmed = normalize_heading_title(&raw_text, config.max_title_chars);
            if trimmed.is_empty() {
                continue;
            }

            let (page_index, top_pt) = if let Some(pm) = page_map
                && let Some((pg, y)) = pm.get(sec_idx, para_idx)
            {
                (pg, Some(y))
            } else {
                (current_estimated_page, Some(DEFAULT_A4_HEIGHT_PT - 72.0))
            };

            let seq = flat.len() + 1;
            let dest_name = make_unique_dest_name(seq, level, &trimmed, &mut used_dest_names);

            flat.push(ExtractedHeading {
                level,
                title: trimmed,
                page_index,
                top_pt,
                dest_name,
            });
        }
    }

    let mut dests = NamedDestRegistry::new();
    let mut stack: Vec<(u8, OutlineNode)> = Vec::new();
    let mut roots: Vec<OutlineNode> = Vec::new();

    for h in flat {
        let explicit_dest = PdfDestination::fit_h(h.page_index, h.top_pt);
        if config.register_named_destinations {
            dests.insert(h.dest_name.clone(), explicit_dest.clone());
        }

        let level_idx = (h.level.saturating_sub(1) as usize).min(5);
        let lstyle = config.level_styles[level_idx];

        let mut node = if config.register_named_destinations && config.link_via_named_destinations {
            OutlineNode::to_named(h.title, h.dest_name.clone())
        } else {
            OutlineNode::new(h.title, explicit_dest)
        };
        node.id = h.dest_name;
        node.color = lstyle.color;
        node.style = lstyle.style;

        // Pop any stack entries whose heading level is >= current heading level.
        while let Some((top_lvl, _)) = stack.last() {
            if *top_lvl >= h.level {
                if let Some((_, finished)) = stack.pop() {
                    if let Some((_, parent)) = stack.last_mut() {
                        parent.push_child(finished);
                    } else {
                        roots.push(finished);
                    }
                }
            } else {
                break;
            }
        }

        stack.push((h.level, node));
    }

    while let Some((_, finished)) = stack.pop() {
        if let Some((_, parent)) = stack.last_mut() {
            parent.push_child(finished);
        } else {
            roots.push(finished);
        }
    }

    let mut tree = OutlineTree::from_roots(roots);
    tree.collapse_beyond_depth(config.max_open_depth);
    (tree, dests)
}

/// Detect heading level `1..=6` for a [`Paragraph`] using style name, `ParaShape::heading_kind`,
/// and optional font-size heuristic.
pub fn detect_paragraph_heading_level(
    doc: &Document,
    para: &Paragraph,
    config: &OutlineExtractConfig,
) -> Option<u8> {
    // 1. Check StyleDef (both localized Korean name and English name).
    if let Some(style) = find_style(doc, para.style_id)
        && let Some(lvl) = parse_heading_level_from_style(style, config.include_toc_styles)
    {
        return Some(lvl);
    }

    // 2. Check ParaShape outline heading metadata (`HeadingKind::Outline`, `heading_level`).
    let ps = doc.doc_info.para_shape(para.para_shape_id);
    if ps.heading_kind == HeadingKind::Outline {
        let lvl = ps.heading_level.saturating_add(1).min(6);
        return Some(lvl);
    }

    // 3. Optional font-size heuristic for large bold standalone titles.
    if config.enable_font_size_heuristic {
        let text = para.plain_text();
        let trimmed = text.trim();
        if !trimmed.is_empty() && trimmed.chars().count() <= 120 {
            let mut max_pt = 0.0f64;
            let mut has_bold = false;
            for run in &para.runs {
                if run.text.trim().is_empty() {
                    continue;
                }
                let cs = doc.doc_info.char_shape(run.char_shape_id);
                let pt = cs.base_size.to_pt();
                if pt > max_pt {
                    max_pt = pt;
                }
                if cs.bold {
                    has_bold = true;
                }
            }
            if has_bold && max_pt >= config.heuristic_min_pt {
                let lvl = if max_pt >= 20.0 {
                    1
                } else if max_pt >= 17.0 {
                    2
                } else {
                    3
                };
                return Some(lvl);
            }
        }
    }

    None
}

fn find_style(doc: &Document, style_id: u16) -> Option<&StyleDef> {
    doc.doc_info
        .styles
        .iter()
        .find(|s| s.id == style_id)
        .or_else(|| doc.doc_info.styles.get(style_id as usize))
}

fn parse_heading_level_from_style(style: &StyleDef, include_toc: bool) -> Option<u8> {
    parse_heading_level_from_name(&style.english_name, include_toc)
        .or_else(|| parse_heading_level_from_name(&style.name, include_toc))
}

fn parse_heading_level_from_name(raw: &str, include_toc: bool) -> Option<u8> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    // Standard English Heading1..Heading6 / Heading 1..Heading 6 / H1..H6 / Outline 1..6
    for prefix in ["heading ", "heading", "outline ", "outline"] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && let Some(lvl) = parse_level_digit(rest.trim())
        {
            return Some(lvl);
        }
    }
    if lower == "title" || trimmed == "제목" || trimmed == "문서 제목" {
        return Some(1);
    }
    if lower == "subtitle" || trimmed == "부제목" {
        return Some(2);
    }

    // Korean Hancom standard styles: 개요 1..6, 제목 1..6, 큰제목/중간제목/작은제목
    for prefix in ["개요 ", "개요", "제목 ", "제목"] {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && let Some(lvl) = parse_level_digit(rest.trim())
        {
            return Some(lvl);
        }
    }

    // TOC styles (`TOC 1`..`TOC 6`, `TOC1`..`TOC6`, `목차 1`..`목차 6`, `차례 1`..`차례 6`)
    if include_toc {
        for prefix in ["toc ", "toc"] {
            if let Some(rest) = lower.strip_prefix(prefix)
                && let Some(lvl) = parse_level_digit(rest.trim())
            {
                return Some(lvl);
            }
        }
        for prefix in ["목차 ", "목차", "차례 ", "차례"] {
            if let Some(rest) = trimmed.strip_prefix(prefix)
                && let Some(lvl) = parse_level_digit(rest.trim())
            {
                return Some(lvl);
            }
        }
    }

    None
}

fn parse_level_digit(s: &str) -> Option<u8> {
    let n: u8 = s.parse().ok()?;
    if (1..=6).contains(&n) { Some(n) } else { None }
}

fn normalize_heading_title(raw: &str, max_chars: usize) -> String {
    let mut collapsed = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_whitespace() || ch.is_control() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(ch);
            prev_space = false;
        }
    }
    let trimmed = collapsed.trim();
    let cap = max_chars.max(8);
    if trimmed.chars().count() <= cap {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(cap - 1).collect();
        out.push('…');
        out
    }
}

fn make_unique_dest_name(seq: usize, level: u8, title: &str, used: &mut HashSet<String>) -> String {
    let slug: String = title
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(24)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let base = if slug.is_empty() {
        format!("h{level}_{seq:03}")
    } else {
        format!("h{level}_{seq:03}_{slug}")
    };
    if used.insert(base.clone()) {
        return base;
    }
    let mut suffix = 2usize;
    loop {
        let candidate = format!("{base}_{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

// ============================================================================
// Balanced `/Names /Dests` Name-Tree Registry & Binary Search Lookup
// ============================================================================

/// Result of emitting a [`NamedDestRegistry`] into `/Names /Dests`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedDestEmission {
    /// Indirect object ID of the `/Dests` name-tree root node.
    pub root_id: u32,
    /// Total number of named destinations emitted.
    pub entry_count: usize,
}

/// Balanced `/Names /Dests` name-tree registry (ISO 32000-1 §12.3.2.3 & §7.9.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NamedDestRegistry {
    entries: BTreeMap<String, PdfDestination>,
    /// Maximum key-value entries per leaf / kids per internal node (default `16`).
    pub max_leaf_size: usize,
    /// Wrap each destination array inside `<< /D [...] >>` dictionary per ISO 32000-1 §12.3.2.3.
    pub wrap_in_dest_dict: bool,
}

impl Default for NamedDestRegistry {
    fn default() -> Self {
        Self {
            entries: BTreeMap::new(),
            max_leaf_size: DEFAULT_TREE_LEAF_LIMIT,
            wrap_in_dest_dict: true,
        }
    }
}

impl NamedDestRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_max_leaf_size(&mut self, max_leaf_size: usize) {
        self.max_leaf_size = max_leaf_size.max(2);
    }

    pub fn insert(&mut self, name: impl Into<String>, dest: PdfDestination) {
        let key = name.into();
        if !key.is_empty() {
            self.entries.insert(key, dest);
        }
    }

    pub fn get(&self, name: &str) -> Option<&PdfDestination> {
        self.entries.get(name)
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &PdfDestination)> {
        self.entries.iter()
    }

    /// Emit all registered named destinations as a balanced PDF Name Tree (`/Limits` + `/Kids`
    /// + `/Names`) strictly ordered by raw unsigned byte sequence.
    pub fn emit(
        &self,
        writer: &mut PdfObjectWriter,
        page_ids: &[u32],
    ) -> Result<Option<NamedDestEmission>> {
        if self.entries.is_empty() {
            return Ok(None);
        }

        let mut pairs: Vec<(Vec<u8>, PdfObj)> = Vec::with_capacity(self.entries.len());
        for (name, dest) in &self.entries {
            let key_bytes = encode_pdf_text_bytes(name, false);
            let dest_obj = dest.to_pdf_obj(page_ids)?;
            let val_obj = if self.wrap_in_dest_dict {
                let mut d = BTreeMap::new();
                d.insert("D".to_string(), dest_obj);
                PdfObj::Dict(d)
            } else {
                dest_obj
            };
            pairs.push((key_bytes, val_obj));
        }

        let root_id = build_balanced_name_tree(writer, pairs, self.max_leaf_size);
        Ok(Some(NamedDestEmission {
            root_id,
            entry_count: self.entries.len(),
        }))
    }
}

/// Binary-search lookup of a named destination in `/Catalog -> /Names -> /Dests`.
pub fn lookup_named_dest(doc: &PdfDocument, name: &str) -> Option<PdfDestination> {
    let dests_root = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("Names"))
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_dict)
        .and_then(|names| names.get("Dests"))?;

    let key_bytes = encode_pdf_text_bytes(name, false);
    let val = lookup_name_tree(doc, dests_root, &key_bytes)?;
    let page_map = build_page_id_to_index(doc);
    PdfDestination::parse_from_pdf_obj(doc, val, &page_map)
}

/// Extract all named destinations from `/Catalog -> /Names -> /Dests` in exact tree order.
pub fn collect_named_dests_from_pdf(doc: &PdfDocument) -> Vec<(String, PdfDestination)> {
    let Some(dests_root) = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("Names"))
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_dict)
        .and_then(|names| names.get("Dests"))
    else {
        return Vec::new();
    };

    let page_map = build_page_id_to_index(doc);
    let raw = collect_name_tree_entries(doc, dests_root);
    let mut out = Vec::with_capacity(raw.len());
    for (k_bytes, v_obj) in raw {
        if let Some(dest) = PdfDestination::parse_from_pdf_obj(doc, v_obj, &page_map) {
            out.push((decode_pdf_text_string(&k_bytes), dest));
        }
    }
    out
}

/// Structural verification report for a PDF Name Tree (verifying ISO 32000-1 §7.9.6 invariants).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameTreeVerification {
    pub total_entries: usize,
    pub leaf_count: usize,
    pub internal_node_count: usize,
    pub max_depth: usize,
    pub strictly_sorted: bool,
    pub limits_valid: bool,
    pub violations: Vec<String>,
}

/// Verify that `/Catalog -> /Names -> /<tree_key>` satisfies all balanced Name Tree invariants:
/// strict ascending unsigned byte ordering across the entire tree, accurate `/Limits [min max]`
/// on every non-root node, no `/Limits` on root, and cycle-free balanced hierarchy.
pub fn verify_catalog_name_tree(doc: &PdfDocument, tree_key: &str) -> Option<NameTreeVerification> {
    let root = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("Names"))
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_dict)
        .and_then(|names| names.get(tree_key))?;

    let mut report = NameTreeVerification {
        strictly_sorted: true,
        limits_valid: true,
        ..NameTreeVerification::default()
    };
    let mut visited = HashSet::new();
    let mut prev_global_key: Option<Vec<u8>> = None;

    verify_name_tree_node(
        doc,
        root,
        true,
        1,
        &mut visited,
        &mut prev_global_key,
        &mut report,
    );
    Some(report)
}

fn verify_name_tree_node(
    doc: &PdfDocument,
    node_obj: &PdfObj,
    is_root: bool,
    depth: usize,
    visited: &mut HashSet<u32>,
    prev_global_key: &mut Option<Vec<u8>>,
    report: &mut NameTreeVerification,
) -> Option<(Vec<u8>, Vec<u8>)> {
    if depth > report.max_depth {
        report.max_depth = depth;
    }
    if let Some((id, _)) = node_obj.as_ref()
        && !visited.insert(id)
    {
        report
            .violations
            .push(format!("Cycle detected at node {id}"));
        return None;
    }
    let Some(dict) = doc.resolve(node_obj).and_then(PdfObj::as_dict) else {
        report
            .violations
            .push("Name-tree node is not a dictionary".to_string());
        return None;
    };

    if is_root && dict.contains_key("Limits") {
        report.limits_valid = false;
        report
            .violations
            .push("Root name-tree node should not carry /Limits".to_string());
    }

    let (actual_min, actual_max) = if let Some(names) = dict
        .get("Names")
        .and_then(|n| doc.resolve(n))
        .and_then(PdfObj::as_array)
    {
        report.leaf_count += 1;
        if !names.len().is_multiple_of(2) {
            report
                .violations
                .push("Leaf /Names array has odd length".to_string());
        }
        let mut first_k: Option<Vec<u8>> = None;
        let mut last_k: Option<Vec<u8>> = None;
        for pair in names.as_chunks::<2>().0 {
            let k = doc
                .resolve(&pair[0])
                .and_then(PdfObj::as_bytes)
                .map(ToOwned::to_owned)
                .unwrap_or_default();
            if let Some(ref prev) = *prev_global_key
                && k <= *prev
            {
                report.strictly_sorted = false;
                report
                    .violations
                    .push("Name-tree keys are not in strict ascending byte order".to_string());
            }
            if first_k.is_none() {
                first_k = Some(k.clone());
            }
            last_k = Some(k.clone());
            *prev_global_key = Some(k);
            report.total_entries += 1;
        }
        (first_k?, last_k?)
    } else if let Some(kids) = dict
        .get("Kids")
        .and_then(|k| doc.resolve(k))
        .and_then(PdfObj::as_array)
    {
        report.internal_node_count += 1;
        let mut first_k: Option<Vec<u8>> = None;
        let mut last_k: Option<Vec<u8>> = None;
        for kid in kids {
            if let Some((c_min, c_max)) =
                verify_name_tree_node(doc, kid, false, depth + 1, visited, prev_global_key, report)
            {
                if first_k.is_none() {
                    first_k = Some(c_min);
                }
                last_k = Some(c_max);
            }
        }
        (first_k?, last_k?)
    } else {
        report
            .violations
            .push("Name-tree node has neither /Names nor /Kids".to_string());
        return None;
    };

    if !is_root {
        match dict
            .get("Limits")
            .and_then(|l| doc.resolve(l))
            .and_then(PdfObj::as_array)
        {
            Some(lim) if lim.len() == 2 => {
                let lim_min = doc.resolve(&lim[0]).and_then(PdfObj::as_bytes);
                let lim_max = doc.resolve(&lim[1]).and_then(PdfObj::as_bytes);
                if lim_min != Some(actual_min.as_slice()) || lim_max != Some(actual_max.as_slice())
                {
                    report.limits_valid = false;
                    report.violations.push(
                        "Node /Limits does not match actual subtree min/max keys".to_string(),
                    );
                }
            }
            _ => {
                report.limits_valid = false;
                report
                    .violations
                    .push("Non-root name-tree node missing valid 2-element /Limits".to_string());
            }
        }
    }

    Some((actual_min, actual_max))
}

// ============================================================================
// Round-Trip `/Outlines` Parser & Doubly-Linked Structure Verifier
// ============================================================================

/// Parsed outline bookmark item returned by [`parse_outlines_from_pdf`].
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedOutlineNode {
    pub obj_id: u32,
    pub title: String,
    pub raw_title_bytes: Vec<u8>,
    pub raw_count: Option<i64>,
    pub color: Option<PdfRgbColor>,
    pub style: OutlineStyleFlags,
    pub destination: Option<PdfDestination>,
    pub uri_action: Option<String>,
    pub children: Vec<ParsedOutlineNode>,
}

/// Complete parsed `/Outlines` tree and structural invariant diagnostics.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedOutlineTree {
    pub root_obj_id: u32,
    pub root_count: Option<i64>,
    pub roots: Vec<ParsedOutlineNode>,
    pub link_invariants_valid: bool,
    pub count_math_valid: bool,
    pub diagnostics: Vec<String>,
}

/// Parse and structurally verify `/Catalog -> /Outlines` from a parsed [`PdfDocument`].
///
/// Verifies:
/// - Doubly-linked `/First`, `/Last`, `/Prev`, `/Next`, `/Parent` integrity
/// - Exact ISO 32000-1 signed `/Count` math on every parent item and the root
/// - UTF-16BE BOM & PDFDocEncoding title decoding
/// - `/C` RGB colors, `/F` bold/italic flags, `/Dest`, and `/A` URI actions.
pub fn parse_outlines_from_pdf(doc: &PdfDocument) -> Result<Option<ParsedOutlineTree>> {
    let Some(outlines_ref) = doc
        .trailer
        .get("Root")
        .and_then(|r| doc.resolve(r))
        .and_then(PdfObj::as_dict)
        .and_then(|cat| cat.get("Outlines"))
    else {
        return Ok(None);
    };

    let root_obj_id = outlines_ref.as_ref().map_or(0, |(n, _)| n);
    let Some(root_dict) = doc.resolve(outlines_ref).and_then(PdfObj::as_dict) else {
        return Err(Hwp2xError::InvalidFormat(
            "/Outlines reference does not resolve to a dictionary".to_string(),
        ));
    };

    let root_count = root_dict
        .get("Count")
        .and_then(|v| doc.resolve(v))
        .and_then(PdfObj::as_i64);

    let page_map = build_page_id_to_index(doc);
    let mut visited = HashSet::new();
    if root_obj_id > 0 {
        visited.insert(root_obj_id);
    }

    let mut diagnostics = Vec::new();
    let mut link_ok = true;
    let mut count_ok = true;

    let first_ref = root_dict
        .get("First")
        .and_then(PdfObj::as_ref)
        .map(|(n, _)| n);
    let last_ref = root_dict
        .get("Last")
        .and_then(PdfObj::as_ref)
        .map(|(n, _)| n);

    let roots = if let Some(first_id) = first_ref {
        parse_outline_chain(
            doc,
            first_id,
            last_ref,
            root_obj_id,
            &page_map,
            &mut visited,
            &mut link_ok,
            &mut count_ok,
            &mut diagnostics,
            0,
        )
    } else {
        Vec::new()
    };

    // Verify Root /Count equals total visible items across all top-level nodes.
    let expected_root_visible: i64 = roots.iter().map(parsed_visible_contribution).sum();
    if let Some(rc) = root_count {
        if rc != expected_root_visible {
            count_ok = false;
            diagnostics.push(format!(
                "Root /Count is {rc}, expected visible item count {expected_root_visible}"
            ));
        }
    } else if expected_root_visible > 0 {
        count_ok = false;
        diagnostics.push(format!(
            "Root /Outlines omitted /Count despite {expected_root_visible} visible items"
        ));
    }

    Ok(Some(ParsedOutlineTree {
        root_obj_id,
        root_count,
        roots,
        link_invariants_valid: link_ok,
        count_math_valid: count_ok,
        diagnostics,
    }))
}

fn parsed_visible_contribution(node: &ParsedOutlineNode) -> i64 {
    let mut total = 1i64;
    if let Some(cnt) = node.raw_count
        && cnt > 0
    {
        for child in &node.children {
            total += parsed_visible_contribution(child);
        }
    }
    total
}

fn parsed_visible_when_open(node: &ParsedOutlineNode) -> i64 {
    node.children.iter().map(parsed_visible_contribution).sum()
}

#[allow(clippy::too_many_arguments)]
fn parse_outline_chain(
    doc: &PdfDocument,
    first_id: u32,
    expected_last_id: Option<u32>,
    expected_parent_id: u32,
    page_map: &HashMap<u32, usize>,
    visited: &mut HashSet<u32>,
    link_ok: &mut bool,
    count_ok: &mut bool,
    diagnostics: &mut Vec<String>,
    depth: usize,
) -> Vec<ParsedOutlineNode> {
    let mut siblings = Vec::new();
    if depth > 64 {
        *link_ok = false;
        diagnostics.push("Outline nesting exceeded maximum safe depth (64)".to_string());
        return siblings;
    }

    let mut cur_opt = Some(first_id);
    let mut prev_expected: Option<u32> = None;
    let mut last_seen_id: Option<u32> = None;

    while let Some(cur_id) = cur_opt {
        if !visited.insert(cur_id) {
            *link_ok = false;
            diagnostics.push(format!(
                "Cycle detected in outline chain at object {cur_id}"
            ));
            break;
        }
        let Some(dict) = doc.get_obj(cur_id).and_then(PdfObj::as_dict) else {
            *link_ok = false;
            diagnostics.push(format!("Outline item {cur_id} missing or not a dictionary"));
            break;
        };

        // Verify /Parent
        let parent_id = dict.get("Parent").and_then(PdfObj::as_ref).map(|(n, _)| n);
        if expected_parent_id > 0 && parent_id != Some(expected_parent_id) {
            *link_ok = false;
            diagnostics.push(format!(
                "Outline item {cur_id} has /Parent {parent_id:?}, expected Some({expected_parent_id})"
            ));
        }

        // Verify /Prev back-link symmetry
        let prev_id = dict.get("Prev").and_then(PdfObj::as_ref).map(|(n, _)| n);
        if prev_id != prev_expected {
            *link_ok = false;
            diagnostics.push(format!(
                "Outline item {cur_id} has /Prev {prev_id:?}, expected {prev_expected:?}"
            ));
        }

        let raw_title_bytes = dict
            .get("Title")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_bytes)
            .map(ToOwned::to_owned)
            .unwrap_or_default();
        let title = decode_pdf_text_string(&raw_title_bytes);

        let raw_count = dict
            .get("Count")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_i64);

        let color = dict
            .get("C")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfRgbColor::from_pdf_obj);

        let style = dict
            .get("F")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_i64)
            .and_then(|n| u32::try_from(n).ok())
            .map_or(OutlineStyleFlags::NORMAL, OutlineStyleFlags::from_raw);

        let destination = dict
            .get("Dest")
            .and_then(|d| PdfDestination::parse_from_pdf_obj(doc, d, page_map));

        let uri_action = dict
            .get("A")
            .and_then(|a| doc.resolve(a))
            .and_then(PdfObj::as_dict)
            .and_then(|ad| {
                if ad.get("S").and_then(PdfObj::as_name) == Some("URI") {
                    ad.get("URI")
                        .and_then(|u| doc.resolve(u))
                        .and_then(PdfObj::as_bytes)
                        .map(decode_pdf_text_string)
                } else {
                    None
                }
            });

        let child_first = dict.get("First").and_then(PdfObj::as_ref).map(|(n, _)| n);
        let child_last = dict.get("Last").and_then(PdfObj::as_ref).map(|(n, _)| n);
        let children = if let Some(cf) = child_first {
            parse_outline_chain(
                doc,
                cf,
                child_last,
                cur_id,
                page_map,
                visited,
                link_ok,
                count_ok,
                diagnostics,
                depth + 1,
            )
        } else {
            Vec::new()
        };

        let node = ParsedOutlineNode {
            obj_id: cur_id,
            title,
            raw_title_bytes,
            raw_count,
            color,
            style,
            destination,
            uri_action,
            children,
        };

        // Verify signed /Count magnitude on items with children.
        if !node.children.is_empty() {
            let expected_mag = parsed_visible_when_open(&node);
            match node.raw_count {
                Some(rc) if rc.abs() == expected_mag => {}
                Some(rc) => {
                    *count_ok = false;
                    diagnostics.push(format!(
                        "Outline item {cur_id} ('{}') has /Count {rc}, expected +/-{expected_mag}",
                        node.title
                    ));
                }
                None => {
                    *count_ok = false;
                    diagnostics.push(format!(
                        "Outline item {cur_id} ('{}') has children but missing /Count",
                        node.title
                    ));
                }
            }
        }

        siblings.push(node);
        last_seen_id = Some(cur_id);
        prev_expected = Some(cur_id);
        cur_opt = dict.get("Next").and_then(PdfObj::as_ref).map(|(n, _)| n);
    }

    if let Some(exp_last) = expected_last_id
        && last_seen_id != Some(exp_last)
    {
        *link_ok = false;
        diagnostics.push(format!(
            "Outline chain under parent {expected_parent_id} ended at {last_seen_id:?}, expected /Last {exp_last}"
        ));
    }

    siblings
}
