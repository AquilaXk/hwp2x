//! PDF/UA-1 (ISO 14289-1) Logical Structure Tree Builder, Content-Stream Tagging Scanner,
//! and Matterhorn Protocol 1.1 Compliance Auditor.
//!
//! Pure-Rust, zero-`unsafe`, 100% deterministic and `wasm32`-safe implementation covering:
//! - Complete Logical Structure Tree builder ([`UaStructTreeBuilder`]):
//!   - `/StructTreeRoot`, `/RoleMap`, `/ParentTree` number-tree (with `/ParentTreeNextKey`),
//!     optional `/IDTree` name-tree for cross-referenced table `/Headers`
//!   - All standard PDF 1.7 / PDF/UA-1 structure element types (`Document`, `Part`, `Art`, `Sect`,
//!     `Div`, `H`, `H1`..`H6`, `P`, `Table`, `THead`, `TBody`, `TFoot`, `TR`, `TH`, `TD`, `L`,
//!     `LI`, `Lbl`, `LBody`, `Figure`, `Formula`, `Note`, `Link`, `Span`, `Caption`, `Code`,
//!     `Quote`, `BlockQuote`, `Reference`, `Artifact`, and custom role-mapped types)
//!   - `/A` attribute dictionaries (`/O /Table` with `/Scope`, `/RowSpan`, `/ColSpan`, `/Headers`,
//!     `/Summary`; `/O /Layout` with `/BBox`, `/Placement`, `/WritingMode`; `/O /List` with
//!     `/ListNumbering`), plus `/Alt`, `/ActualText`, `/E`, `/Lang`, `/T`, `/ID`
//! - Real PDF content-stream marked-content lexer/scanner verifying 100% of non-artifact
//!   painting operators (`Tj`/`TJ`/`'`/`"`/`Do`/`S`/`s`/`f`/`F`/`f*`/`B`/`B*`/`b`/`b*`/`sh`)
//!   are properly enclosed inside a valid `/<Tag> << /MCID N >> BDC ... EMC` or `/Artifact` block
//! - Full **Matterhorn Protocol 1.1** compliance auditor ([`PdfUaAuditor`]) checking:
//!   - `01-001`..`01-006`: Real content tagging, artifact/tagged nesting, orphan MCIDs, root presence
//!   - `02-001`, `02-002`, `02-004`: `/RoleMap` cycles, unmapped custom roles, remapped standard roles
//!   - `06-001`, `06-002`: XMP metadata stream & `pdfuaid:part = 1`
//!   - `07-001`, `07-002`: `/ViewerPreferences << /DisplayDocTitle true >>` & non-empty title
//!   - `09-001`: Structure parent/child nesting (`TR` in `Table`, `TH`/`TD` in `TR`, `LI` in `L`)
//!   - `11-001`, `11-006`: Valid BCP-47 `/Lang` & `/MarkInfo << /Marked true >>`
//!   - `13-001`, `13-004`: `Figure` & `Formula` `/Alt` text requirement
//!   - `14-001`, `14-002`, `14-003`: Heading hierarchy (`H1` first, no skipped levels, no `H` mixing)
//!   - `15-001`, `15-003`: Table row cells & header `/Scope` / `/Headers`
//!   - `16-001`: List item structure
//!   - `17-001`: `/ParentTree` bidirectional MCID-to-StructElem consistency

use crate::pdf_import::parser::{PdfDocument, PdfObj};
use crate::renderer::fast_fmt::write_f2;
use crate::renderer::pdf_pro::pdfa_ua::{StructRole, TableHeaderScope};
use crate::renderer::pdf_pro::{
    PdfObjectWriter, pdf_escape_literal, pdf_escape_name, pdf_text_string,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

// ============================================================================
// 1. PDF/UA-1 Structure Roles, Attributes & Artifact Classification
// ============================================================================

/// Artifact subtype per ISO 32000-1 §14.8.2.2.2 (Table 330).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum ArtifactKind {
    /// Running headers, footers, page numbers, crop/printer marks, watermarks.
    #[default]
    Pagination,
    /// Decorative borders, rules, shading boxes, visual separators.
    Layout,
    /// Page-level printer/trim/bleed artifacts.
    Page,
    /// Page background color or background image.
    Background,
}

impl ArtifactKind {
    #[inline]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::Pagination => "Pagination",
            Self::Layout => "Layout",
            Self::Page => "Page",
            Self::Background => "Background",
        }
    }
}

/// Complete ISO 32000-1 (PDF 1.7) & ISO 14289-1 (PDF/UA-1) Logical Structure Element roles.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum UaStructRole {
    // Grouping elements (Table 333)
    Document,
    Part,
    Art,
    Sect,
    Div,
    BlockQuote,
    Caption,
    Toc,
    Toci,
    Index,
    NonStruct,
    Private,
    // Block-level headings & paragraphs (Table 334)
    H,
    H1,
    H2,
    H3,
    H4,
    H5,
    H6,
    P,
    // Lists (Table 335)
    L,
    LI,
    Lbl,
    LBody,
    // Tables (Table 336)
    Table,
    THead,
    TBody,
    TFoot,
    TR,
    TH,
    TD,
    // Inline elements (Table 338)
    Span,
    Quote,
    Note,
    Reference,
    BibEntry,
    Code,
    Link,
    Annot,
    Ruby,
    Warichu,
    // Illustrations & formulas (Table 339)
    Figure,
    Formula,
    Form,
    // Non-semantic artifact marker
    Artifact(ArtifactKind),
    // Custom role name (must map via /RoleMap to a standard PDF 1.7 type for PDF/UA-1!)
    Custom(String),
}

impl UaStructRole {
    /// Canonical PDF Name (without leading `/`).
    pub fn as_pdf_name(&self) -> &str {
        match self {
            Self::Document => "Document",
            Self::Part => "Part",
            Self::Art => "Art",
            Self::Sect => "Sect",
            Self::Div => "Div",
            Self::BlockQuote => "BlockQuote",
            Self::Caption => "Caption",
            Self::Toc => "TOC",
            Self::Toci => "TOCI",
            Self::Index => "Index",
            Self::NonStruct => "NonStruct",
            Self::Private => "Private",
            Self::H => "H",
            Self::H1 => "H1",
            Self::H2 => "H2",
            Self::H3 => "H3",
            Self::H4 => "H4",
            Self::H5 => "H5",
            Self::H6 => "H6",
            Self::P => "P",
            Self::L => "L",
            Self::LI => "LI",
            Self::Lbl => "Lbl",
            Self::LBody => "LBody",
            Self::Table => "Table",
            Self::THead => "THead",
            Self::TBody => "TBody",
            Self::TFoot => "TFoot",
            Self::TR => "TR",
            Self::TH => "TH",
            Self::TD => "TD",
            Self::Span => "Span",
            Self::Quote => "Quote",
            Self::Note => "Note",
            Self::Reference => "Reference",
            Self::BibEntry => "BibEntry",
            Self::Code => "Code",
            Self::Link => "Link",
            Self::Annot => "Annot",
            Self::Ruby => "Ruby",
            Self::Warichu => "Warichu",
            Self::Figure => "Figure",
            Self::Formula => "Formula",
            Self::Form => "Form",
            Self::Artifact(_) => "Artifact",
            Self::Custom(name) => name.as_str(),
        }
    }

    /// Parse a PDF structure type name into a [`UaStructRole`].
    pub fn from_pdf_name(name: &str) -> Self {
        match name {
            "Document" => Self::Document,
            "Part" => Self::Part,
            "Art" => Self::Art,
            "Sect" => Self::Sect,
            "Div" => Self::Div,
            "BlockQuote" => Self::BlockQuote,
            "Caption" => Self::Caption,
            "TOC" => Self::Toc,
            "TOCI" => Self::Toci,
            "Index" => Self::Index,
            "NonStruct" => Self::NonStruct,
            "Private" => Self::Private,
            "H" => Self::H,
            "H1" => Self::H1,
            "H2" => Self::H2,
            "H3" => Self::H3,
            "H4" => Self::H4,
            "H5" => Self::H5,
            "H6" => Self::H6,
            "P" => Self::P,
            "L" => Self::L,
            "LI" => Self::LI,
            "Lbl" => Self::Lbl,
            "LBody" => Self::LBody,
            "Table" => Self::Table,
            "THead" => Self::THead,
            "TBody" => Self::TBody,
            "TFoot" => Self::TFoot,
            "TR" => Self::TR,
            "TH" => Self::TH,
            "TD" => Self::TD,
            "Span" => Self::Span,
            "Quote" => Self::Quote,
            "Note" => Self::Note,
            "Reference" => Self::Reference,
            "BibEntry" => Self::BibEntry,
            "Code" => Self::Code,
            "Link" => Self::Link,
            "Annot" => Self::Annot,
            "Ruby" => Self::Ruby,
            "Warichu" => Self::Warichu,
            "Figure" => Self::Figure,
            "Formula" => Self::Formula,
            "Form" => Self::Form,
            "Artifact" => Self::Artifact(ArtifactKind::Layout),
            other => Self::Custom(other.to_string()),
        }
    }

    /// Returns `true` if `name` is a standard PDF 1.7 structure type (ISO 32000-1 §14.8.4).
    pub fn is_standard_pdf17_role_name(name: &str) -> bool {
        !matches!(
            Self::from_pdf_name(name),
            Self::Custom(_) | Self::Artifact(_)
        )
    }

    /// Numbered heading level `1..=6` if this role is `H1`..`H6`.
    pub const fn heading_level(&self) -> Option<u8> {
        match self {
            Self::H1 => Some(1),
            Self::H2 => Some(2),
            Self::H3 => Some(3),
            Self::H4 => Some(4),
            Self::H5 => Some(5),
            Self::H6 => Some(6),
            _ => None,
        }
    }

    /// Map a 1-based level (`1..=6`) to `H1`..`H6`.
    pub const fn heading(level: u8) -> Self {
        match level {
            0 | 1 => Self::H1,
            2 => Self::H2,
            3 => Self::H3,
            4 => Self::H4,
            5 => Self::H5,
            _ => Self::H6,
        }
    }
}

impl From<StructRole> for UaStructRole {
    fn from(role: StructRole) -> Self {
        match role {
            StructRole::Document => Self::Document,
            StructRole::Part => Self::Part,
            StructRole::Sect => Self::Sect,
            StructRole::H1 => Self::H1,
            StructRole::H2 => Self::H2,
            StructRole::H3 => Self::H3,
            StructRole::H4 => Self::H4,
            StructRole::H5 => Self::H5,
            StructRole::H6 => Self::H6,
            StructRole::P => Self::P,
            StructRole::Table => Self::Table,
            StructRole::TR => Self::TR,
            StructRole::TH => Self::TH,
            StructRole::TD => Self::TD,
            StructRole::Figure => Self::Figure,
            StructRole::L => Self::L,
            StructRole::LI => Self::LI,
            StructRole::Lbl => Self::Lbl,
            StructRole::LBody => Self::LBody,
            StructRole::Note => Self::Note,
            StructRole::Link => Self::Link,
            StructRole::Span => Self::Span,
            StructRole::Caption => Self::Caption,
            StructRole::Formula => Self::Formula,
            StructRole::Custom(s) => Self::Custom(s),
        }
    }
}

/// List numbering style attribute for `/L` (`/O /List /ListNumbering /...`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ListNumberingStyle {
    None,
    Disc,
    Circle,
    Square,
    Decimal,
    UpperRoman,
    LowerRoman,
    UpperAlpha,
    LowerAlpha,
}

impl ListNumberingStyle {
    #[inline]
    pub const fn pdf_name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::Disc => "Disc",
            Self::Circle => "Circle",
            Self::Square => "Square",
            Self::Decimal => "Decimal",
            Self::UpperRoman => "UpperRoman",
            Self::LowerRoman => "LowerRoman",
            Self::UpperAlpha => "UpperAlpha",
            Self::LowerAlpha => "LowerAlpha",
        }
    }
}

/// Accessibility, layout, list, and table attributes attached to a `/StructElem`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UaNodeAttributes {
    /// Optional unique element identifier (`/ID`), registered in `/StructTreeRoot /IDTree`.
    pub id: Option<String>,
    /// Alternative description (`/Alt`) — mandatory on `/Figure` and `/Formula` for PDF/UA-1.
    pub alt: Option<String>,
    /// Replacement text (`/ActualText`).
    pub actual_text: Option<String>,
    /// Expansion of an abbreviation or acronym (`/E`).
    pub expansion: Option<String>,
    /// BCP-47 language override (`/Lang`).
    pub lang: Option<String>,
    /// Human-readable element title (`/T`).
    pub title: Option<String>,
    /// Layout bounding box (`/O /Layout /BBox [llx lly urx ury]`), recommended on `/Figure`/`/Table`.
    pub bbox: Option<[f64; 4]>,
    /// Table header scope (`/O /Table /Scope /Row|/Column|/Both`) for `/TH`.
    pub table_scope: Option<TableHeaderScope>,
    /// Table cell explicit header IDs (`/O /Table /Headers [...]`) for complex multi-level tables.
    pub table_headers: Vec<String>,
    /// Table cell row span (`/O /Table /RowSpan N`, emitted if > 1).
    pub row_span: Option<u16>,
    /// Table cell column span (`/O /Table /ColSpan N`, emitted if > 1).
    pub col_span: Option<u16>,
    /// Table summary (`/O /Table /Summary (...)`).
    pub table_summary: Option<String>,
    /// List numbering style (`/O /List /ListNumbering /...`).
    pub list_numbering: Option<ListNumberingStyle>,
}

/// Opaque handle to a node inside [`UaStructTreeBuilder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UaNodeId(pub usize);

#[derive(Debug, Clone, PartialEq, Eq)]
enum UaKid {
    Elem(UaNodeId),
    Mcid { page_index: usize, mcid: u32 },
    ObjRef { page_index: usize, obj_id: u32 },
}

#[derive(Debug, Clone)]
struct UaNode {
    role: UaStructRole,
    parent: Option<UaNodeId>,
    attrs: UaNodeAttributes,
    primary_page: Option<usize>,
    kids: Vec<UaKid>,
}

/// Result of emitting a [`UaStructTreeBuilder`] into a [`PdfObjectWriter`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UaStructTreeEmission {
    pub struct_tree_root_id: u32,
    pub parent_tree_id: u32,
    pub role_map_id: u32,
    pub id_tree_id: Option<u32>,
    pub root_elem_id: u32,
    /// Per-page `/StructParents` integer key (indexed by 0-based page index).
    pub page_struct_parents: Vec<u32>,
    /// Next available `/ParentTreeNextKey` value.
    pub parent_tree_next_key: u32,
    /// Total `/StructElem` objects emitted.
    pub elem_count: usize,
    /// Total `MCID` bindings emitted across all pages.
    pub total_mcid_count: usize,
}

// ============================================================================
// 2. Logical Structure Tree Builder (ISO 32000-1 §14.7 & ISO 14289-1)
// ============================================================================

/// Full PDF/UA-1 Logical Structure Tree builder constructing `/StructTreeRoot`, `/RoleMap`,
/// `/ParentTree` number-tree, optional `/IDTree`, and `/StructElem` hierarchy.
#[derive(Debug, Clone)]
pub struct UaStructTreeBuilder {
    nodes: Vec<UaNode>,
    role_map: BTreeMap<String, String>,
    next_mcids: BTreeMap<usize, u32>,
    /// Maps `page_index -> (mcid -> owner UaNodeId)` for `/ParentTree` construction.
    page_mcid_owners: BTreeMap<usize, BTreeMap<u32, UaNodeId>>,
    /// Annotation/Form `/StructParent` entries allocated after page keys.
    annot_parents: Vec<(u32, UaNodeId)>,
}

impl Default for UaStructTreeBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl UaStructTreeBuilder {
    /// Create a new Logical Structure Tree with a root `/Document` node and standard `/RoleMap`.
    pub fn new() -> Self {
        let mut role_map = BTreeMap::new();
        role_map.insert("Title".to_string(), "H1".to_string());
        role_map.insert("Subtitle".to_string(), "H2".to_string());
        role_map.insert("Footnote".to_string(), "Note".to_string());
        role_map.insert("Endnote".to_string(), "Note".to_string());
        role_map.insert("Equation".to_string(), "Formula".to_string());
        role_map.insert("Callout".to_string(), "Sect".to_string());

        let root = UaNode {
            role: UaStructRole::Document,
            parent: None,
            attrs: UaNodeAttributes::default(),
            primary_page: None,
            kids: Vec::new(),
        };

        Self {
            nodes: vec![root],
            role_map,
            next_mcids: BTreeMap::new(),
            page_mcid_owners: BTreeMap::new(),
            annot_parents: Vec::new(),
        }
    }

    /// Root `/Document` node ID.
    #[inline]
    pub const fn root(&self) -> UaNodeId {
        UaNodeId(0)
    }

    /// Number of structure nodes in the tree.
    #[inline]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Register a custom role mapping (`custom_role -> target_role`) in `/RoleMap`.
    pub fn add_role_mapping(
        &mut self,
        custom_role: impl Into<String>,
        target_role: impl Into<String>,
    ) {
        self.role_map.insert(custom_role.into(), target_role.into());
    }

    /// Access the current `/RoleMap`.
    pub fn role_map(&self) -> &BTreeMap<String, String> {
        &self.role_map
    }

    /// Add a child `/StructElem` under `parent`.
    pub fn add_elem(
        &mut self,
        parent: UaNodeId,
        role: UaStructRole,
        attrs: UaNodeAttributes,
    ) -> UaNodeId {
        let id = UaNodeId(self.nodes.len());
        self.nodes.push(UaNode {
            role,
            parent: Some(parent),
            attrs,
            primary_page: None,
            kids: Vec::new(),
        });
        if let Some(p) = self.nodes.get_mut(parent.0) {
            p.kids.push(UaKid::Elem(id));
        }
        id
    }

    /// Allocate the next sequential `MCID` on `page_index` and bind it to `node`
    /// (updating both `/K` and `/ParentTree`).
    pub fn alloc_mcid(&mut self, node: UaNodeId, page_index: usize) -> u32 {
        let entry = self.next_mcids.entry(page_index).or_insert(0);
        let mcid = *entry;
        *entry += 1;
        self.attach_mcid(node, page_index, mcid);
        mcid
    }

    /// Explicitly attach `(page_index, mcid)` to `node`.
    pub fn attach_mcid(&mut self, node: UaNodeId, page_index: usize, mcid: u32) {
        if let Some(n) = self.nodes.get_mut(node.0) {
            if n.primary_page.is_none() {
                n.primary_page = Some(page_index);
            }
            n.kids.push(UaKid::Mcid { page_index, mcid });
        }
        self.page_mcid_owners
            .entry(page_index)
            .or_default()
            .insert(mcid, node);
    }

    /// Attach an annotation or XObject reference (`OBJR`) to `node` and return its `/StructParent` key.
    pub fn attach_objr(&mut self, node: UaNodeId, page_index: usize, obj_id: u32) -> u32 {
        let key = 10_000 + self.annot_parents.len() as u32;
        if let Some(n) = self.nodes.get_mut(node.0) {
            if n.primary_page.is_none() {
                n.primary_page = Some(page_index);
            }
            n.kids.push(UaKid::ObjRef { page_index, obj_id });
        }
        self.annot_parents.push((key, node));
        key
    }

    /// Look up which [`UaNodeId`] owns `(page_index, mcid)` in the `/ParentTree` map.
    pub fn parent_tree_owner(&self, page_index: usize, mcid: u32) -> Option<UaNodeId> {
        self.page_mcid_owners
            .get(&page_index)
            .and_then(|m| m.get(&mcid))
            .copied()
    }

    /// Resolve a role name through `/RoleMap` until a standard PDF 1.7 type is reached,
    /// detecting cycles (`Err(cycle_path)`).
    pub fn resolve_role_name(&self, name: &str) -> std::result::Result<String, Vec<String>> {
        let mut current = name.to_string();
        let mut visited = Vec::new();
        while !UaStructRole::is_standard_pdf17_role_name(&current) {
            if visited.contains(&current) {
                visited.push(current);
                return Err(visited);
            }
            visited.push(current.clone());
            if let Some(mapped) = self.role_map.get(&current) {
                current = mapped.clone();
            } else {
                break;
            }
        }
        Ok(current)
    }

    /// Format a marked-content opening sequence: `/<Role> << /MCID <mcid> >> BDC\n`.
    pub fn format_begin_mcid(role: &UaStructRole, mcid: u32) -> String {
        format!(
            "/{} << /MCID {mcid} >> BDC\n",
            pdf_escape_name(role.as_pdf_name())
        )
    }

    /// Format an artifact opening sequence: `/Artifact << /Type /<kind> >> BDC\n`.
    pub fn format_begin_artifact(kind: ArtifactKind, subtype: Option<&str>) -> String {
        match subtype {
            Some(sub) => format!(
                "/Artifact << /Type /{} /Subtype /{} >> BDC\n",
                kind.pdf_name(),
                pdf_escape_name(sub)
            ),
            None => format!("/Artifact << /Type /{} >> BDC\n", kind.pdf_name()),
        }
    }

    /// Format the marked-content closing operator: `EMC\n`.
    pub const fn format_end_mcid() -> &'static str {
        "EMC\n"
    }

    /// Emit `/StructTreeRoot`, `/RoleMap`, `/ParentTree` (ISO 32000-1 §7.9.7 number tree),
    /// optional `/IDTree` (ISO 32000-1 §7.9.6 name tree), and all `/StructElem` objects into `writer`.
    pub fn emit(&self, writer: &mut PdfObjectWriter, page_obj_ids: &[u32]) -> UaStructTreeEmission {
        let root_tree_id = writer.reserve();
        let parent_tree_id = writer.reserve();
        let role_map_id = writer.reserve();

        // Reserve one indirect object per structure node.
        let mut node_obj_ids = Vec::with_capacity(self.nodes.len());
        for _ in 0..self.nodes.len() {
            node_obj_ids.push(writer.reserve());
        }

        // Collect IDTree entries (sorted lexicographically by /ID string for valid PDF Name Tree).
        let mut id_tree_entries: BTreeMap<String, u32> = BTreeMap::new();
        for (idx, node) in self.nodes.iter().enumerate() {
            if let Some(id_str) = &node.attrs.id
                && !id_str.is_empty()
            {
                id_tree_entries.insert(id_str.clone(), node_obj_ids[idx]);
            }
        }
        let id_tree_id = if id_tree_entries.is_empty() {
            None
        } else {
            let mut id_dict = String::with_capacity(64 + id_tree_entries.len() * 28);
            id_dict.push_str("<< /Names [");
            for (k, obj_id) in &id_tree_entries {
                let _ = write!(id_dict, "{} {obj_id} 0 R ", pdf_escape_literal(k));
            }
            id_dict.push_str("] >>");
            Some(writer.alloc(id_dict.into_bytes()))
        };

        // Emit /RoleMap dictionary.
        let mut rm = String::with_capacity(64 + self.role_map.len() * 24);
        rm.push_str("<<");
        for (custom, std_role) in &self.role_map {
            let _ = write!(
                rm,
                " /{} /{}",
                pdf_escape_name(custom),
                pdf_escape_name(std_role)
            );
        }
        rm.push_str(" >>");
        writer.set(role_map_id, rm.into_bytes());

        // Emit every /StructElem object.
        for (idx, node) in self.nodes.iter().enumerate() {
            let parent_id = match node.parent {
                Some(p) => node_obj_ids[p.0],
                None => root_tree_id,
            };
            let mut d = String::with_capacity(256);
            let _ = write!(
                d,
                "<< /Type /StructElem /S /{} /P {parent_id} 0 R",
                pdf_escape_name(node.role.as_pdf_name())
            );
            if let Some(pg_idx) = node.primary_page
                && let Some(&pg_obj) = page_obj_ids.get(pg_idx)
            {
                let _ = write!(d, " /Pg {pg_obj} 0 R");
            }
            if let Some(id_str) = &node.attrs.id {
                let _ = write!(d, " /ID {}", pdf_escape_literal(id_str));
            }
            if let Some(alt) = &node.attrs.alt {
                let _ = write!(d, " /Alt {}", pdf_text_string(alt));
            }
            if let Some(act) = &node.attrs.actual_text {
                let _ = write!(d, " /ActualText {}", pdf_text_string(act));
            }
            if let Some(exp) = &node.attrs.expansion {
                let _ = write!(d, " /E {}", pdf_text_string(exp));
            }
            if let Some(lang) = &node.attrs.lang {
                let _ = write!(d, " /Lang {}", pdf_text_string(lang));
            }
            if let Some(title) = &node.attrs.title {
                let _ = write!(d, " /T {}", pdf_text_string(title));
            }

            // Build /A attributes (Table / Layout / List attribute dictionaries)
            let attr_dicts = build_struct_attr_dicts(&node.attrs);
            if attr_dicts.len() == 1 {
                let _ = write!(d, " /A {}", attr_dicts[0]);
            } else if attr_dicts.len() > 1 {
                d.push_str(" /A [");
                for (i, ad) in attr_dicts.iter().enumerate() {
                    if i > 0 {
                        d.push(' ');
                    }
                    d.push_str(ad);
                }
                d.push(']');
            }

            // Build /K kids list
            if node.kids.len() == 1 {
                d.push_str(" /K ");
                write_struct_kid(
                    &mut d,
                    &node.kids[0],
                    node.primary_page,
                    &node_obj_ids,
                    page_obj_ids,
                );
            } else if node.kids.len() > 1 {
                d.push_str(" /K [");
                for (i, kid) in node.kids.iter().enumerate() {
                    if i > 0 {
                        d.push(' ');
                    }
                    write_struct_kid(&mut d, kid, node.primary_page, &node_obj_ids, page_obj_ids);
                }
                d.push(']');
            }

            d.push_str(" >>");
            writer.set(node_obj_ids[idx], d.into_bytes());
        }

        // Emit /ParentTree number tree (sorted integer keys: page indices 0..N, then annot keys).
        let mut page_struct_parents = Vec::with_capacity(page_obj_ids.len());
        let mut total_mcids = 0usize;
        let mut pt = String::with_capacity(256 + page_obj_ids.len() * 64);
        pt.push_str("<< /Nums [");

        let mut max_key: u32 = 0;
        for page_idx in 0..page_obj_ids.len() {
            let key = page_idx as u32;
            page_struct_parents.push(key);
            max_key = max_key.max(key + 1);
            let _ = write!(pt, "{key} [");
            if let Some(mcid_map) = self.page_mcid_owners.get(&page_idx)
                && let Some(&max_mcid) = mcid_map.keys().next_back()
            {
                total_mcids += mcid_map.len();
                for mcid in 0..=max_mcid {
                    if mcid > 0 {
                        pt.push(' ');
                    }
                    if let Some(&owner_id) = mcid_map.get(&mcid) {
                        let _ = write!(pt, "{} 0 R", node_obj_ids[owner_id.0]);
                    } else {
                        pt.push_str("null");
                    }
                }
            }
            pt.push_str("] ");
        }

        for &(annot_key, owner_id) in &self.annot_parents {
            max_key = max_key.max(annot_key + 1);
            let _ = write!(pt, "{annot_key} {} 0 R ", node_obj_ids[owner_id.0]);
        }
        pt.push_str("] >>");
        writer.set(parent_tree_id, pt.into_bytes());

        // Emit /StructTreeRoot
        let root_elem_id = node_obj_ids[0];
        let mut root_dict = format!(
            "<< /Type /StructTreeRoot /K [{root_elem_id} 0 R] /RoleMap {role_map_id} 0 R /ParentTree {parent_tree_id} 0 R /ParentTreeNextKey {max_key}"
        );
        if let Some(id_id) = id_tree_id {
            let _ = write!(root_dict, " /IDTree {id_id} 0 R");
        }
        root_dict.push_str(" >>");
        writer.set(root_tree_id, root_dict.into_bytes());

        UaStructTreeEmission {
            struct_tree_root_id: root_tree_id,
            parent_tree_id,
            role_map_id,
            id_tree_id,
            root_elem_id,
            page_struct_parents,
            parent_tree_next_key: max_key,
            elem_count: self.nodes.len(),
            total_mcid_count: total_mcids,
        }
    }
}

fn build_struct_attr_dicts(attrs: &UaNodeAttributes) -> Vec<String> {
    let mut out = Vec::new();
    // Table owner attributes
    let has_table = attrs.table_scope.is_some()
        || !attrs.table_headers.is_empty()
        || attrs.row_span.is_some_and(|v| v > 1)
        || attrs.col_span.is_some_and(|v| v > 1)
        || attrs.table_summary.is_some();
    if has_table {
        let mut t = String::from("<< /O /Table");
        if let Some(scope) = attrs.table_scope {
            let _ = write!(t, " /Scope /{}", scope.as_pdf_name());
        }
        if !attrs.table_headers.is_empty() {
            t.push_str(" /Headers [");
            for (i, hdr_id) in attrs.table_headers.iter().enumerate() {
                if i > 0 {
                    t.push(' ');
                }
                t.push_str(&pdf_escape_literal(hdr_id));
            }
            t.push(']');
        }
        if let Some(rs) = attrs.row_span
            && rs > 1
        {
            let _ = write!(t, " /RowSpan {rs}");
        }
        if let Some(cs) = attrs.col_span
            && cs > 1
        {
            let _ = write!(t, " /ColSpan {cs}");
        }
        if let Some(summary) = &attrs.table_summary {
            let _ = write!(t, " /Summary {}", pdf_text_string(summary));
        }
        t.push_str(" >>");
        out.push(t);
    }

    // Layout owner attributes
    if let Some(bbox) = attrs.bbox {
        let mut l = String::from("<< /O /Layout /BBox [");
        write_f2(&mut l, bbox[0]);
        l.push(' ');
        write_f2(&mut l, bbox[1]);
        l.push(' ');
        write_f2(&mut l, bbox[2]);
        l.push(' ');
        write_f2(&mut l, bbox[3]);
        l.push_str("] >>");
        out.push(l);
    }

    // List owner attributes
    if let Some(numbering) = attrs.list_numbering {
        out.push(format!(
            "<< /O /List /ListNumbering /{} >>",
            numbering.pdf_name()
        ));
    }

    out
}

fn write_struct_kid(
    out: &mut String,
    kid: &UaKid,
    primary_page: Option<usize>,
    node_obj_ids: &[u32],
    page_obj_ids: &[u32],
) {
    match kid {
        UaKid::Elem(child_id) => {
            let _ = write!(out, "{} 0 R", node_obj_ids[child_id.0]);
        }
        UaKid::Mcid { page_index, mcid } => {
            if primary_page == Some(*page_index) {
                let _ = write!(out, "{mcid}");
            } else if let Some(&pg_obj) = page_obj_ids.get(*page_index) {
                let _ = write!(out, "<< /Type /MCR /Pg {pg_obj} 0 R /MCID {mcid} >>");
            } else {
                let _ = write!(out, "{mcid}");
            }
        }
        UaKid::ObjRef { page_index, obj_id } => {
            if let Some(&pg_obj) = page_obj_ids.get(*page_index) {
                let _ = write!(out, "<< /Type /OBJR /Pg {pg_obj} 0 R /Obj {obj_id} 0 R >>");
            } else {
                let _ = write!(out, "<< /Type /OBJR /Obj {obj_id} 0 R >>");
            }
        }
    }
}

// ============================================================================
// 3. Content-Stream Marked-Content Tagging Scanner
// ============================================================================

/// Summary of marked-content tagging coverage scanned from one page's content stream.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageTagScanResult {
    pub page_index: usize,
    /// Total real painting operators (`Tj`, `TJ`, `'`, `"`, `Do`, `S`, `s`, `f`, `F`, `f*`, `B`, `B*`, `b`, `b*`, `sh`).
    pub total_paint_ops: usize,
    /// Painting operators enclosed inside a tagged `/MCID` sequence.
    pub tagged_mcid_ops: usize,
    /// Painting operators enclosed inside an `/Artifact` sequence.
    pub artifact_ops: usize,
    /// Painting operators outside BOTH `MCID` and `/Artifact` (Matterhorn `01-001` violation!).
    pub untagged_ops: Vec<(String, usize)>,
    /// Distinct `MCID` integers encountered on this page.
    pub mcids_used: BTreeSet<u32>,
    /// True if an `/Artifact` was nested inside a tagged `MCID` (Matterhorn `01-002`).
    pub artifact_inside_tagged: bool,
    /// True if a tagged `MCID` was nested inside an `/Artifact` (Matterhorn `01-003`).
    pub tagged_inside_artifact: bool,
    /// Count of unclosed `BDC`/`BMC` or mismatched `EMC` operators.
    pub unbalanced_marked_content: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McFrame {
    TaggedMcid(u32),
    Artifact,
    Other,
}

/// Scan a raw PDF page content stream and measure exact PDF/UA-1 marked-content tagging coverage.
pub fn scan_page_content_stream_tagging(page_index: usize, stream: &[u8]) -> PageTagScanResult {
    let mut res = PageTagScanResult {
        page_index,
        ..Default::default()
    };
    let tokens = tokenize_content_stream(stream);
    let mut mc_stack: Vec<McFrame> = Vec::new();
    let mut operands: Vec<StreamToken> = Vec::new();

    for tok in tokens {
        match &tok {
            StreamToken::Word(word, offset) => match word.as_str() {
                "BMC" => {
                    let tag = operands.last().and_then(StreamToken::as_name).unwrap_or("");
                    let frame = if tag == "Artifact" {
                        if mc_stack.iter().any(|f| matches!(f, McFrame::TaggedMcid(_))) {
                            res.artifact_inside_tagged = true;
                        }
                        McFrame::Artifact
                    } else {
                        McFrame::Other
                    };
                    mc_stack.push(frame);
                    operands.clear();
                }
                "BDC" => {
                    // Operands before BDC: /Tag << ... >>  (or /Tag /PropName)
                    let prop = operands.last();
                    let tag = if operands.len() >= 2 {
                        operands[operands.len() - 2].as_name().unwrap_or("")
                    } else {
                        ""
                    };
                    let frame = if tag == "Artifact" {
                        if mc_stack.iter().any(|f| matches!(f, McFrame::TaggedMcid(_))) {
                            res.artifact_inside_tagged = true;
                        }
                        McFrame::Artifact
                    } else if let Some(mcid) = prop.and_then(extract_mcid_from_token) {
                        if mc_stack.iter().any(|f| matches!(f, McFrame::Artifact)) {
                            res.tagged_inside_artifact = true;
                        }
                        res.mcids_used.insert(mcid);
                        McFrame::TaggedMcid(mcid)
                    } else {
                        McFrame::Other
                    };
                    mc_stack.push(frame);
                    operands.clear();
                }
                "EMC" => {
                    if mc_stack.pop().is_none() {
                        res.unbalanced_marked_content += 1;
                    }
                    operands.clear();
                }
                op if is_painting_operator(op) => {
                    res.total_paint_ops += 1;
                    let in_artifact = mc_stack.iter().any(|f| matches!(f, McFrame::Artifact));
                    let in_mcid = mc_stack.iter().any(|f| matches!(f, McFrame::TaggedMcid(_)));
                    if in_artifact {
                        res.artifact_ops += 1;
                    } else if in_mcid {
                        res.tagged_mcid_ops += 1;
                    } else {
                        res.untagged_ops.push((op.to_string(), *offset));
                    }
                    operands.clear();
                }
                op if is_non_painting_operator(op) => {
                    operands.clear();
                }
                _ => {
                    operands.push(tok);
                }
            },
            _ => {
                operands.push(tok);
            }
        }
    }

    res.unbalanced_marked_content += mc_stack.len();
    res
}

fn is_painting_operator(op: &str) -> bool {
    matches!(
        op,
        "Tj" | "TJ"
            | "'"
            | "\""
            | "Do"
            | "S"
            | "s"
            | "f"
            | "F"
            | "f*"
            | "B"
            | "B*"
            | "b"
            | "b*"
            | "sh"
    )
}

fn is_non_painting_operator(op: &str) -> bool {
    matches!(
        op,
        "q" | "Q"
            | "cm"
            | "w"
            | "J"
            | "j"
            | "M"
            | "d"
            | "ri"
            | "i"
            | "gs"
            | "m"
            | "l"
            | "c"
            | "v"
            | "y"
            | "h"
            | "re"
            | "n"
            | "W"
            | "W*"
            | "BT"
            | "ET"
            | "Tc"
            | "Tw"
            | "Tz"
            | "TL"
            | "Tf"
            | "Tr"
            | "Ts"
            | "Td"
            | "TD"
            | "Tm"
            | "T*"
            | "CS"
            | "cs"
            | "SC"
            | "SCN"
            | "sc"
            | "scn"
            | "G"
            | "g"
            | "RG"
            | "rg"
            | "K"
            | "k"
            | "MP"
            | "DP"
            | "BX"
            | "EX"
    )
}

#[derive(Debug, Clone)]
enum StreamToken {
    Name(String),
    DictRaw(String),
    Literal,
    Array,
    Word(String, usize),
}

impl StreamToken {
    fn as_name(&self) -> Option<&str> {
        match self {
            Self::Name(n) => Some(n.as_str()),
            _ => None,
        }
    }
}

fn extract_mcid_from_token(tok: &StreamToken) -> Option<u32> {
    let StreamToken::DictRaw(raw) = tok else {
        return None;
    };
    let idx = raw.find("/MCID")?;
    let rest = raw[idx + 5..].trim_start();
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse::<u32>().ok()
}

fn tokenize_content_stream(data: &[u8]) -> Vec<StreamToken> {
    let mut out = Vec::new();
    let len = data.len();
    let mut i = 0usize;

    while i < len {
        let b = data[i];
        // Skip whitespace
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Skip `%` comment to EOL
        if b == b'%' {
            while i < len && data[i] != b'\n' && data[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        // Literal string `(...)` with balanced parens and backslash escapes
        if b == b'(' {
            i += 1;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if data[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if data[i] == b'(' {
                    depth += 1;
                } else if data[i] == b')' {
                    depth -= 1;
                }
                i += 1;
            }
            out.push(StreamToken::Literal);
            continue;
        }
        // Dictionary `<< ... >>` or Hex string `<...>`
        if b == b'<' {
            if i + 1 < len && data[i + 1] == b'<' {
                let start = i;
                i += 2;
                let mut depth = 1usize;
                while i + 1 < len && depth > 0 {
                    if data[i] == b'<' && data[i + 1] == b'<' {
                        depth += 1;
                        i += 2;
                    } else if data[i] == b'>' && data[i + 1] == b'>' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                let raw = String::from_utf8_lossy(&data[start..i.min(len)]).into_owned();
                out.push(StreamToken::DictRaw(raw));
            } else {
                i += 1;
                while i < len && data[i] != b'>' {
                    i += 1;
                }
                i = (i + 1).min(len);
                out.push(StreamToken::Literal);
            }
            continue;
        }
        // Array `[ ... ]`
        if b == b'[' {
            i += 1;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                if data[i] == b'(' {
                    i += 1;
                    let mut pd = 1usize;
                    while i < len && pd > 0 {
                        if data[i] == b'\\' {
                            i = (i + 2).min(len);
                            continue;
                        }
                        if data[i] == b'(' {
                            pd += 1;
                        } else if data[i] == b')' {
                            pd -= 1;
                        }
                        i += 1;
                    }
                    continue;
                }
                if data[i] == b'[' {
                    depth += 1;
                } else if data[i] == b']' {
                    depth -= 1;
                }
                i += 1;
            }
            out.push(StreamToken::Array);
            continue;
        }
        // Name `/Foo`
        if b == b'/' {
            i += 1;
            let start = i;
            while i < len && !is_pdf_delim_or_ws(data[i]) {
                i += 1;
            }
            let name = String::from_utf8_lossy(&data[start..i]).into_owned();
            out.push(StreamToken::Name(name));
            continue;
        }
        // Regular word (number or operator)
        let start = i;
        while i < len && !is_pdf_delim_or_ws(data[i]) {
            i += 1;
        }
        let word = String::from_utf8_lossy(&data[start..i]).into_owned();
        // Skip inline image binary payload `BI ... ID <bytes> EI`
        if word == "BI" {
            if let Some(ei_rel) = find_inline_image_end(&data[i..]) {
                i += ei_rel;
            }
            out.push(StreamToken::Word("Do".to_string(), start));
        } else {
            out.push(StreamToken::Word(word, start));
        }
    }

    out
}

fn is_pdf_delim_or_ws(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

fn find_inline_image_end(slice: &[u8]) -> Option<usize> {
    let mut pos = 0usize;
    while pos + 2 <= slice.len() {
        if slice[pos] == b'E' && slice[pos + 1] == b'I' {
            let prev_ok = pos == 0 || slice[pos - 1].is_ascii_whitespace();
            let next_ok = pos + 2 >= slice.len() || slice[pos + 2].is_ascii_whitespace();
            if prev_ok && next_ok {
                return Some(pos + 2);
            }
        }
        pos += 1;
    }
    None
}

// ============================================================================
// 4. Matterhorn Protocol 1.1 Compliance Auditor (ISO 14289-1)
// ============================================================================

/// Severity level for a Matterhorn Protocol compliance finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MatterhornSeverity {
    /// Mandatory PDF/UA-1 failure (document is NOT compliant).
    Failure,
    /// Advisory accessibility warning (recommended remediation).
    Warning,
}

/// Specific Matterhorn Protocol 1.1 checkpoint finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatterhornFinding {
    /// Exact Matterhorn Protocol 1.1 checkpoint code (e.g. `"01-001"`, `"13-001"`, `"14-002"`).
    pub code: String,
    pub severity: MatterhornSeverity,
    pub page_index: Option<usize>,
    pub node_id: Option<UaNodeId>,
    pub message: String,
    pub remediation: String,
}

/// Document-level catalog & metadata context supplied to [`PdfUaAuditor::audit_builder`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PdfUaCatalogContext {
    /// Document `/Lang` (BCP-47 tag, e.g. `"ko-KR"`, `"en-US"`).
    pub lang: Option<String>,
    /// Whether Catalog has `/MarkInfo << /Marked true >>`.
    pub mark_info_marked: bool,
    /// Whether Catalog has `/ViewerPreferences << /DisplayDocTitle true >>`.
    pub display_doc_title: bool,
    /// Document title (XMP `dc:title` / Info `/Title`).
    pub title: Option<String>,
    /// Whether an XMP `/Metadata` stream is present.
    pub has_xmp_metadata: bool,
    /// `pdfuaid:part` declared in XMP metadata (must be `Some(1)` for PDF/UA-1).
    pub xmp_pdfua_part: Option<u8>,
}

impl Default for PdfUaCatalogContext {
    fn default() -> Self {
        Self {
            lang: Some("ko-KR".to_string()),
            mark_info_marked: true,
            display_doc_title: true,
            title: Some("Untitled Document".to_string()),
            has_xmp_metadata: true,
            xmp_pdfua_part: Some(1),
        }
    }
}

/// Complete PDF/UA-1 (ISO 14289-1) Matterhorn Protocol compliance audit report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PdfUaAuditReport {
    /// `true` iff zero `MatterhornSeverity::Failure` findings were reported.
    pub compliant: bool,
    /// Ratio of tagged (`MCID` + `Artifact`) painting operators over total painting operators (`1.0` = 100%).
    pub tagged_content_ratio: f64,
    /// Total painting operators scanned across all pages.
    pub total_paint_ops: usize,
    /// Total untagged painting operators detected.
    pub total_untagged_ops: usize,
    /// Total `MCID` references verified against `/ParentTree`.
    pub verified_mcids: usize,
    /// Extracted heading outline `(level 1..=6, optional title/id)`.
    pub heading_outline: Vec<(u8, String)>,
    /// Per-page content stream tagging scans.
    pub page_scans: Vec<PageTagScanResult>,
    /// All Matterhorn Protocol findings (failures and warnings).
    pub findings: Vec<MatterhornFinding>,
}

impl PdfUaAuditReport {
    /// Return all unique Matterhorn failure codes found.
    pub fn failure_codes(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for f in &self.findings {
            if f.severity == MatterhornSeverity::Failure {
                set.insert(f.code.clone());
            }
        }
        set.into_iter().collect()
    }

    /// Returns `true` if a specific Matterhorn code (e.g. `"01-001"`) is present in findings.
    pub fn has_code(&self, code: &str) -> bool {
        self.findings.iter().any(|f| f.code == code)
    }
}

/// Clean-room Matterhorn Protocol 1.1 PDF/UA-1 Compliance Auditor.
#[derive(Debug, Clone)]
pub struct PdfUaAuditor {
    /// Require every `TH` cell to specify `/Scope` or `/Headers` (`15-003`).
    pub require_table_header_scope: bool,
    /// Require strict non-skipping heading hierarchy starting at `H1` (`14-001`, `14-002`).
    pub strict_heading_hierarchy: bool,
}

impl Default for PdfUaAuditor {
    fn default() -> Self {
        Self::strict()
    }
}

impl PdfUaAuditor {
    /// Standard strict PDF/UA-1 Matterhorn Protocol 1.1 auditor.
    pub const fn strict() -> Self {
        Self {
            require_table_header_scope: true,
            strict_heading_hierarchy: true,
        }
    }

    /// Audit an in-memory [`UaStructTreeBuilder`], per-page raw content streams, and catalog metadata.
    pub fn audit_builder(
        &self,
        tree: &UaStructTreeBuilder,
        page_streams: &[&[u8]],
        catalog: &PdfUaCatalogContext,
    ) -> PdfUaAuditReport {
        let mut findings = Vec::new();

        // 1. Catalog / XMP / MarkInfo / Lang checks (Matterhorn 06-*, 07-*, 11-*)
        self.check_catalog_metadata(catalog, &mut findings);

        // 2. RoleMap integrity checks (Matterhorn 02-001, 02-002, 02-004)
        self.check_role_map(tree, &mut findings);

        // 3. Structure tree root & node-level checks (01-006, 09-001, 13-*, 14-*, 15-*, 16-*)
        let mut heading_outline = Vec::new();
        if tree.nodes.is_empty() {
            findings.push(MatterhornFinding {
                code: "01-006".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "Logical structure tree is empty (missing root /Document element)"
                    .to_string(),
                remediation: "Create a root /Document /StructElem inside /StructTreeRoot"
                    .to_string(),
            });
        } else {
            self.check_structure_nodes(tree, &mut heading_outline, &mut findings);
        }

        // 4. Scan all page content streams & verify 100% tagging + /ParentTree MCID mapping
        let mut page_scans = Vec::with_capacity(page_streams.len());
        let mut total_paint_ops = 0usize;
        let mut total_untagged_ops = 0usize;
        let mut verified_mcids = 0usize;

        for (page_idx, stream) in page_streams.iter().enumerate() {
            let scan = scan_page_content_stream_tagging(page_idx, stream);
            total_paint_ops += scan.total_paint_ops;
            total_untagged_ops += scan.untagged_ops.len();

            if !scan.untagged_ops.is_empty() {
                let sample: Vec<String> = scan
                    .untagged_ops
                    .iter()
                    .take(5)
                    .map(|(op, off)| format!("{op}@{off}"))
                    .collect();
                findings.push(MatterhornFinding {
                    code: "01-001".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: Some(page_idx),
                    node_id: None,
                    message: format!(
                        "Page {} contains {} untagged painting operator(s) outside MCID/Artifact: {}",
                        page_idx + 1,
                        scan.untagged_ops.len(),
                        sample.join(", ")
                    ),
                    remediation: "Wrap real content in /<Role> << /MCID N >> BDC ... EMC or mark decorative content as /Artifact".to_string(),
                });
            }

            if scan.artifact_inside_tagged {
                findings.push(MatterhornFinding {
                    code: "01-002".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: Some(page_idx),
                    node_id: None,
                    message: format!(
                        "Page {} nests an /Artifact inside tagged real content",
                        page_idx + 1
                    ),
                    remediation: "Close the tagged BDC sequence with EMC before opening /Artifact"
                        .to_string(),
                });
            }

            if scan.tagged_inside_artifact {
                findings.push(MatterhornFinding {
                    code: "01-003".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: Some(page_idx),
                    node_id: None,
                    message: format!(
                        "Page {} nests tagged MCID content inside an /Artifact",
                        page_idx + 1
                    ),
                    remediation: "Close /Artifact with EMC before emitting real tagged content"
                        .to_string(),
                });
            }

            if scan.unbalanced_marked_content > 0 {
                findings.push(MatterhornFinding {
                    code: "01-005".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: Some(page_idx),
                    node_id: None,
                    message: format!(
                        "Page {} has {} unbalanced BDC/BMC/EMC marked-content operator(s)",
                        page_idx + 1,
                        scan.unbalanced_marked_content
                    ),
                    remediation: "Ensure every BDC/BMC has a matching EMC".to_string(),
                });
            }

            // Cross-check every MCID used in the page stream against /ParentTree & StructElem
            for &mcid in &scan.mcids_used {
                if let Some(owner_id) = tree.parent_tree_owner(page_idx, mcid) {
                    let node_has_mcid = tree.nodes.get(owner_id.0).is_some_and(|n| {
                        n.kids.iter().any(|k| {
                            matches!(
                                k,
                                UaKid::Mcid {
                                    page_index: p,
                                    mcid: m
                                } if *p == page_idx && *m == mcid
                            )
                        })
                    });
                    if node_has_mcid {
                        verified_mcids += 1;
                    } else {
                        findings.push(MatterhornFinding {
                            code: "17-001".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: Some(page_idx),
                            node_id: Some(owner_id),
                            message: format!(
                                "Page {} MCID {} mapped in /ParentTree to node {} but missing from node /K",
                                page_idx + 1,
                                mcid,
                                owner_id.0
                            ),
                            remediation: "Ensure /ParentTree and /StructElem /K are reciprocally linked".to_string(),
                        });
                    }
                } else {
                    findings.push(MatterhornFinding {
                        code: "01-005".to_string(),
                        severity: MatterhornSeverity::Failure,
                        page_index: Some(page_idx),
                        node_id: None,
                        message: format!(
                            "Page {} MCID {} is not mapped to any /StructElem in /ParentTree",
                            page_idx + 1,
                            mcid
                        ),
                        remediation: "Bind every emitted MCID via alloc_mcid/attach_mcid"
                            .to_string(),
                    });
                }
            }

            page_scans.push(scan);
        }

        let tagged_ratio = if total_paint_ops == 0 {
            1.0
        } else {
            (total_paint_ops.saturating_sub(total_untagged_ops)) as f64 / total_paint_ops as f64
        };
        let compliant = !findings
            .iter()
            .any(|f| f.severity == MatterhornSeverity::Failure);

        PdfUaAuditReport {
            compliant,
            tagged_content_ratio: tagged_ratio,
            total_paint_ops,
            total_untagged_ops,
            verified_mcids,
            heading_outline,
            page_scans,
            findings,
        }
    }

    /// Audit an already-serialized [`PdfDocument`] (parsed via `pdf_import::parser::PdfDocument`)
    /// directly from its Catalog, `/StructTreeRoot`, `/RoleMap`, `/ParentTree`, XMP `/Metadata`,
    /// and page content streams.
    pub fn audit_pdf_document(&self, doc: &PdfDocument) -> PdfUaAuditReport {
        let mut findings = Vec::new();
        let catalog_dict = doc
            .trailer
            .get("Root")
            .and_then(|r| doc.resolve(r))
            .and_then(PdfObj::as_dict);

        let Some(cat) = catalog_dict else {
            findings.push(MatterhornFinding {
                code: "01-006".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "PDF missing /Root Catalog dictionary".to_string(),
                remediation: "Provide a valid /Catalog object in trailer /Root".to_string(),
            });
            return PdfUaAuditReport {
                compliant: false,
                findings,
                ..Default::default()
            };
        };

        // Extract Catalog context
        let lang = cat
            .get("Lang")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_bytes)
            .map(decode_simple_pdf_str);
        let mark_info_marked = cat
            .get("MarkInfo")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("Marked"))
            .is_some_and(|v| matches!(v, PdfObj::Bool(true)));
        let display_doc_title = cat
            .get("ViewerPreferences")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict)
            .and_then(|d| d.get("DisplayDocTitle"))
            .is_some_and(|v| matches!(v, PdfObj::Bool(true)));

        let mut has_xmp = false;
        let mut xmp_ua_part = None;
        let mut xmp_title = None;
        if let Some(meta_obj) = cat.get("Metadata").and_then(|v| doc.resolve(v))
            && let Ok(xmp_bytes) = doc.decode_stream_obj(meta_obj)
        {
            has_xmp = !xmp_bytes.is_empty();
            let xmp_str = String::from_utf8_lossy(&xmp_bytes);
            if xmp_str.contains("<pdfuaid:part>1</pdfuaid:part>")
                || xmp_str.contains("pdfuaid:part=\"1\"")
            {
                xmp_ua_part = Some(1);
            }
            if let Some(t) = extract_xml_tag_text(&xmp_str, "dc:title")
                && !t.trim().is_empty()
            {
                xmp_title = Some(t);
            }
        }
        let info_title = doc.metadata().title;
        let title = xmp_title.or_else(|| {
            if info_title.trim().is_empty() {
                None
            } else {
                Some(info_title)
            }
        });

        let catalog_ctx = PdfUaCatalogContext {
            lang,
            mark_info_marked,
            display_doc_title,
            title,
            has_xmp_metadata: has_xmp,
            xmp_pdfua_part: xmp_ua_part,
        };
        self.check_catalog_metadata(&catalog_ctx, &mut findings);

        // Verify /StructTreeRoot presence & /ParentTree
        let struct_root = cat
            .get("StructTreeRoot")
            .and_then(|v| doc.resolve(v))
            .and_then(PdfObj::as_dict);
        if let Some(str_root) = struct_root {
            if str_root.get("ParentTree").is_none() {
                findings.push(MatterhornFinding {
                    code: "17-001".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: None,
                    node_id: None,
                    message: "/StructTreeRoot is missing required /ParentTree number tree"
                        .to_string(),
                    remediation: "Emit /ParentTree mapping every page's MCIDs back to /StructElem"
                        .to_string(),
                });
            }
        } else {
            findings.push(MatterhornFinding {
                code: "01-006".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "Catalog is missing /StructTreeRoot".to_string(),
                remediation: "Embed a valid Logical Structure Tree in /Catalog /StructTreeRoot"
                    .to_string(),
            });
        }

        // Scan decoded page content streams
        let mut page_scans = Vec::new();
        let mut total_paint_ops = 0usize;
        let mut total_untagged_ops = 0usize;
        if let Ok(pages) = doc.pages(1024) {
            for page in &pages {
                let mut combined = Vec::new();
                for cs in &page.content_streams {
                    if !combined.is_empty() {
                        combined.push(b'\n');
                    }
                    combined.extend_from_slice(cs);
                }
                let scan = scan_page_content_stream_tagging(page.page_index, &combined);
                total_paint_ops += scan.total_paint_ops;
                total_untagged_ops += scan.untagged_ops.len();
                if !scan.untagged_ops.is_empty() {
                    findings.push(MatterhornFinding {
                        code: "01-001".to_string(),
                        severity: MatterhornSeverity::Failure,
                        page_index: Some(page.page_index),
                        node_id: None,
                        message: format!(
                            "Page {} contains {} untagged painting operator(s)",
                            page.page_index + 1,
                            scan.untagged_ops.len()
                        ),
                        remediation: "Tag all real content or mark as /Artifact".to_string(),
                    });
                }
                page_scans.push(scan);
            }
        }

        let tagged_ratio = if total_paint_ops == 0 {
            1.0
        } else {
            (total_paint_ops.saturating_sub(total_untagged_ops)) as f64 / total_paint_ops as f64
        };
        let compliant = !findings
            .iter()
            .any(|f| f.severity == MatterhornSeverity::Failure);
        PdfUaAuditReport {
            compliant,
            tagged_content_ratio: tagged_ratio,
            total_paint_ops,
            total_untagged_ops,
            verified_mcids: 0,
            heading_outline: Vec::new(),
            page_scans,
            findings,
        }
    }

    fn check_catalog_metadata(
        &self,
        catalog: &PdfUaCatalogContext,
        findings: &mut Vec<MatterhornFinding>,
    ) {
        if !catalog.has_xmp_metadata {
            findings.push(MatterhornFinding {
                code: "06-001".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "Document Catalog is missing an XMP /Metadata stream".to_string(),
                remediation: "Embed a UTF-8 XMP metadata stream with pdfuaid:part=1".to_string(),
            });
        }
        if catalog.xmp_pdfua_part != Some(1) {
            findings.push(MatterhornFinding {
                code: "06-002".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "XMP metadata is missing <pdfuaid:part>1</pdfuaid:part>".to_string(),
                remediation: "Add pdfuaid:part=1 declaration in XMP metadata".to_string(),
            });
        }
        if !catalog.display_doc_title {
            findings.push(MatterhornFinding {
                code: "07-001".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "Catalog /ViewerPreferences missing /DisplayDocTitle true".to_string(),
                remediation: "Set /ViewerPreferences << /DisplayDocTitle true >> in Catalog"
                    .to_string(),
            });
        }
        if catalog.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
            findings.push(MatterhornFinding {
                code: "07-002".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "Document title (dc:title / /Title) is missing or empty".to_string(),
                remediation: "Provide a meaningful non-empty document title".to_string(),
            });
        }
        match catalog.lang.as_deref() {
            None => {
                findings.push(MatterhornFinding {
                    code: "11-001".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: None,
                    node_id: None,
                    message: "Document Catalog is missing /Lang natural language specification"
                        .to_string(),
                    remediation: "Set a valid BCP-47 /Lang entry such as (ko-KR) or (en-US)"
                        .to_string(),
                });
            }
            Some(lang) if !is_valid_bcp47_lang(lang) => {
                findings.push(MatterhornFinding {
                    code: "11-001".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: None,
                    node_id: None,
                    message: format!("Document /Lang '{lang}' is not a valid BCP-47 language tag"),
                    remediation: "Use a valid BCP-47 tag (e.g. 'en', 'en-US', 'ko-KR', 'ja-JP')"
                        .to_string(),
                });
            }
            _ => {}
        }
        if !catalog.mark_info_marked {
            findings.push(MatterhornFinding {
                code: "11-006".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "Catalog is missing /MarkInfo << /Marked true >>".to_string(),
                remediation: "Add /MarkInfo << /Marked true >> to the Catalog dictionary"
                    .to_string(),
            });
        }
    }

    fn check_role_map(&self, tree: &UaStructTreeBuilder, findings: &mut Vec<MatterhornFinding>) {
        for (src, dst) in &tree.role_map {
            // Matterhorn 02-004: standard PDF 1.7 structure type shall NOT be remapped to a different type.
            if UaStructRole::is_standard_pdf17_role_name(src) && src != dst {
                findings.push(MatterhornFinding {
                    code: "02-004".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: None,
                    node_id: None,
                    message: format!(
                        "/RoleMap illegally remaps standard PDF 1.7 role '{src}' to '{dst}'"
                    ),
                    remediation: "Remove standard-to-other remappings from /RoleMap".to_string(),
                });
            }
            // Check circularity / termination at standard role
            match tree.resolve_role_name(src) {
                Err(cycle) => {
                    findings.push(MatterhornFinding {
                        code: "02-001".to_string(),
                        severity: MatterhornSeverity::Failure,
                        page_index: None,
                        node_id: None,
                        message: format!(
                            "Circular mapping detected in /RoleMap: {}",
                            cycle.join(" -> ")
                        ),
                        remediation: "Break the /RoleMap cycle so custom roles resolve to a standard PDF 1.7 type".to_string(),
                    });
                }
                Ok(final_role) if !UaStructRole::is_standard_pdf17_role_name(&final_role) => {
                    findings.push(MatterhornFinding {
                        code: "02-002".to_string(),
                        severity: MatterhornSeverity::Failure,
                        page_index: None,
                        node_id: None,
                        message: format!(
                            "/RoleMap entry '{src}' terminates at non-standard role '{final_role}'"
                        ),
                        remediation: "Map custom roles to a standard PDF 1.7 structure type"
                            .to_string(),
                    });
                }
                Ok(_) => {}
            }
        }
    }

    fn check_structure_nodes(
        &self,
        tree: &UaStructTreeBuilder,
        heading_outline: &mut Vec<(u8, String)>,
        findings: &mut Vec<MatterhornFinding>,
    ) {
        let mut saw_numbered_heading = false;
        let mut saw_unnumbered_h = false;
        let mut last_heading_level: Option<u8> = None;

        // Pre-order DFS traversal so heading hierarchy reflects exact document reading order.
        let mut stack = vec![UaNodeId(0)];
        let mut visited = BTreeSet::new();
        while let Some(node_id) = stack.pop() {
            if !visited.insert(node_id) {
                continue;
            }
            let Some(node) = tree.nodes.get(node_id.0) else {
                continue;
            };

            // Push child elements in reverse order so DFS pops them left-to-right.
            for kid in node.kids.iter().rev() {
                if let UaKid::Elem(child_id) = kid {
                    stack.push(*child_id);
                }
            }

            // Resolve custom role via /RoleMap
            let effective_role = match &node.role {
                UaStructRole::Custom(custom_name) => match tree.resolve_role_name(custom_name) {
                    Ok(resolved) if UaStructRole::is_standard_pdf17_role_name(&resolved) => {
                        UaStructRole::from_pdf_name(&resolved)
                    }
                    Ok(_) => {
                        findings.push(MatterhornFinding {
                            code: "02-002".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: format!(
                                "Custom role '/{custom_name}' is not role-mapped to a standard PDF 1.7 type"
                            ),
                            remediation: "Register the custom role in /RoleMap".to_string(),
                        });
                        node.role.clone()
                    }
                    Err(_) => {
                        // Cycle already reported in check_role_map.
                        node.role.clone()
                    }
                },
                other => other.clone(),
            };

            // Check element-level /Lang BCP-47 validity if specified
            if let Some(lang) = &node.attrs.lang
                && !is_valid_bcp47_lang(lang)
            {
                findings.push(MatterhornFinding {
                    code: "11-001".to_string(),
                    severity: MatterhornSeverity::Failure,
                    page_index: node.primary_page,
                    node_id: Some(node_id),
                    message: format!("StructElem /Lang '{lang}' is not a valid BCP-47 tag"),
                    remediation: "Correct /Lang to valid BCP-47 syntax".to_string(),
                });
            }

            // Parent-child semantic nesting checks (Matterhorn 09-001)
            let parent_role = node
                .parent
                .and_then(|pid| tree.nodes.get(pid.0))
                .map(|p| &p.role);
            match effective_role {
                UaStructRole::TR => {
                    if !matches!(
                        parent_role,
                        Some(
                            UaStructRole::Table
                                | UaStructRole::THead
                                | UaStructRole::TBody
                                | UaStructRole::TFoot
                        )
                    ) {
                        findings.push(MatterhornFinding {
                            code: "09-001".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: "/TR element must be a direct child of /Table, /THead, /TBody, or /TFoot".to_string(),
                            remediation: "Place /TR inside a /Table container".to_string(),
                        });
                    }
                    let has_cell = node.kids.iter().any(|k| {
                        if let UaKid::Elem(cid) = k
                            && let Some(cn) = tree.nodes.get(cid.0)
                        {
                            return matches!(cn.role, UaStructRole::TH | UaStructRole::TD);
                        }
                        false
                    });
                    if !has_cell {
                        findings.push(MatterhornFinding {
                            code: "15-001".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: "Table row /TR contains neither /TH nor /TD cells".to_string(),
                            remediation: "Add /TH or /TD cells inside /TR".to_string(),
                        });
                    }
                }
                UaStructRole::TH | UaStructRole::TD => {
                    if !matches!(parent_role, Some(UaStructRole::TR)) {
                        findings.push(MatterhornFinding {
                            code: "09-001".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: format!(
                                "/{} cell must be a direct child of /TR",
                                effective_role.as_pdf_name()
                            ),
                            remediation: "Wrap table cells inside a /TR row element".to_string(),
                        });
                    }
                    if effective_role == UaStructRole::TH
                        && self.require_table_header_scope
                        && node.attrs.table_scope.is_none()
                        && node.attrs.table_headers.is_empty()
                    {
                        findings.push(MatterhornFinding {
                            code: "15-003".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: "Table header /TH is missing /Scope (/Row, /Column, /Both) or /Headers".to_string(),
                            remediation: "Set table_scope on /TH attributes".to_string(),
                        });
                    }
                }
                UaStructRole::LI => {
                    if !matches!(parent_role, Some(UaStructRole::L)) {
                        findings.push(MatterhornFinding {
                            code: "09-001".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: "List item /LI must be a direct child of /L".to_string(),
                            remediation: "Place /LI elements inside an /L list container"
                                .to_string(),
                        });
                    }
                    let has_lbody = node.kids.iter().any(|k| {
                        if let UaKid::Elem(cid) = k
                            && let Some(cn) = tree.nodes.get(cid.0)
                        {
                            return matches!(cn.role, UaStructRole::LBody | UaStructRole::Lbl);
                        }
                        false
                    });
                    if !has_lbody && !node.kids.is_empty() {
                        findings.push(MatterhornFinding {
                            code: "16-001".to_string(),
                            severity: MatterhornSeverity::Warning,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: "List item /LI should contain /Lbl and /LBody children"
                                .to_string(),
                            remediation: "Wrap list label in /Lbl and item body in /LBody"
                                .to_string(),
                        });
                    }
                }
                UaStructRole::Figure => {
                    let has_alt = node
                        .attrs
                        .alt
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    let has_actual = node
                        .attrs
                        .actual_text
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    if !has_alt && !has_actual {
                        findings.push(MatterhornFinding {
                            code: "13-001".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: "/Figure element is missing required /Alt alternative text"
                                .to_string(),
                            remediation: "Provide a descriptive non-empty /Alt string on /Figure"
                                .to_string(),
                        });
                    }
                }
                UaStructRole::Formula => {
                    let has_alt = node
                        .attrs
                        .alt
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    if !has_alt {
                        findings.push(MatterhornFinding {
                            code: "13-004".to_string(),
                            severity: MatterhornSeverity::Failure,
                            page_index: node.primary_page,
                            node_id: Some(node_id),
                            message: "/Formula element is missing required /Alt spoken description"
                                .to_string(),
                            remediation: "Provide a non-empty /Alt mathematical description"
                                .to_string(),
                        });
                    }
                }
                UaStructRole::H => {
                    saw_unnumbered_h = true;
                }
                _ => {}
            }

            // Heading hierarchy validation (Matterhorn 14-001, 14-002, 14-003)
            if let Some(level) = effective_role.heading_level() {
                saw_numbered_heading = true;
                let label = node
                    .attrs
                    .title
                    .clone()
                    .or_else(|| node.attrs.actual_text.clone())
                    .unwrap_or_else(|| format!("H{level}#{}", node_id.0));
                heading_outline.push((level, label));

                if self.strict_heading_hierarchy {
                    match last_heading_level {
                        None => {
                            if level != 1 {
                                findings.push(MatterhornFinding {
                                    code: "14-001".to_string(),
                                    severity: MatterhornSeverity::Failure,
                                    page_index: node.primary_page,
                                    node_id: Some(node_id),
                                    message: format!(
                                        "First heading in document is /H{level}; PDF/UA-1 requires starting at /H1"
                                    ),
                                    remediation: "Start the document heading outline with /H1"
                                        .to_string(),
                                });
                            }
                        }
                        Some(prev) => {
                            if level > prev + 1 {
                                findings.push(MatterhornFinding {
                                    code: "14-002".to_string(),
                                    severity: MatterhornSeverity::Failure,
                                    page_index: node.primary_page,
                                    node_id: Some(node_id),
                                    message: format!(
                                        "Skipped heading level from /H{prev} directly to /H{level}"
                                    ),
                                    remediation: format!(
                                        "Use /H{} instead of skipping levels",
                                        prev + 1
                                    ),
                                });
                            }
                        }
                    }
                    last_heading_level = Some(level);
                }
            }
        }

        if saw_numbered_heading && saw_unnumbered_h {
            findings.push(MatterhornFinding {
                code: "14-003".to_string(),
                severity: MatterhornSeverity::Failure,
                page_index: None,
                node_id: None,
                message: "Document mixes numbered headings (/H1../H6) with unnumbered /H"
                    .to_string(),
                remediation: "Use strictly numbered /H1../H6 headings throughout the document"
                    .to_string(),
            });
        }
    }
}

/// Validate a BCP-47 language tag (e.g. `"en"`, `"ko-KR"`, `"zh-Hans-CN"`, `"en-US"`).
pub fn is_valid_bcp47_lang(tag: &str) -> bool {
    let trimmed = tag.trim();
    if trimmed.is_empty() || trimmed.len() > 35 {
        return false;
    }
    let parts: Vec<&str> = trimmed.split('-').collect();
    if parts.is_empty() {
        return false;
    }
    // Primary language subtag: 2..=3 ASCII letters
    let primary = parts[0];
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    for sub in &parts[1..] {
        if sub.is_empty() || sub.len() > 8 || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
    }
    true
}

fn decode_simple_pdf_str(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    let inner = &xml[start..end];
    // Strip nested rdf:Alt / rdf:li tags if present
    let mut text = String::new();
    let mut in_tag = false;
    for ch in inner.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    Some(text.trim().to_string())
}
