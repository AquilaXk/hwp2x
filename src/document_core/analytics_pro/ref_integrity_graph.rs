//! Document Internal Reference, Citation & Dependency Graph Analyzer.
//!
//! Builds a typed directed graph across:
//! - Headings (`HeadingKind::Outline`, heading styles, and numbered section titles)
//! - Bookmarks (`FieldKind::Bookmark`)
//! - Footnotes & Endnotes (`InlineControl::Footnote`)
//! - Tables (`InlineControl::Table`, with caption detection + sequential numbering)
//! - Figures (`InlineControl::Picture`, `Chart`, `Emf`, captioned `Shape`)
//! - Equations (`InlineControl::Equation`, with equation label extraction)
//! - Hyperlinks (`FieldKind::Hyperlink`, internal `#target` vs external URLs)
//! - Binary Assets (`DocInfo.bin_data`)
//!
//! Detects:
//! - Broken internal bookmarks & empty hyperlink targets
//! - Duplicate bookmarks
//! - Orphaned footnotes/endnotes (empty body, duplicate numbers, or invalid anchors)
//! - Unreferenced tables, figures, and captioned equations (e.g. `표 3이 본문에서 인용되지 않음`)
//! - Dangling body citations to non-existent tables/figures/equations
//! - Numbering gaps (e.g. `표 1, 표 2, 표 4` -> missing `표 3`) & duplicate sequence numbers
//! - Heading outline level skips (`H1 -> H3`)
//! - Circular cross-references via Tarjan's Strongly Connected Components (SCC) + cycle tracing
//! - Missing & unused `BinData` binary assets.

use crate::model::{
    Document, FieldControl, FieldKind, FootnoteObject, HeadingKind, InlineControl, Paragraph,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

// ============================================================================
// Configuration & Graph Data Types
// ============================================================================

/// Configuration for [`analyze_reference_integrity`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefIntegrityConfig {
    /// Flag tables that are never cited in body prose (e.g. `표 3이 본문에서 인용되지 않음`).
    pub check_unreferenced_tables: bool,
    /// Flag figures (pictures/charts/EMFs) that are never cited in body prose.
    pub check_unreferenced_figures: bool,
    /// Flag explicitly numbered equations that are never cited in body prose.
    pub check_unreferenced_equations: bool,
    /// Flag numbering gaps such as `표 1, 표 2, 표 4`.
    pub check_numbering_gaps: bool,
    /// Detect circular cross-references across bookmarks, sections, and footnotes.
    pub check_circular_references: bool,
    /// Verify `BinData` asset references (missing & unused binary blobs).
    pub check_bindata_assets: bool,
    /// Flag outline heading level jumps (`H1 -> H3`).
    pub check_heading_skips: bool,
}

impl Default for RefIntegrityConfig {
    fn default() -> Self {
        Self {
            check_unreferenced_tables: true,
            check_unreferenced_figures: true,
            check_unreferenced_equations: true,
            check_numbering_gaps: true,
            check_circular_references: true,
            check_bindata_assets: true,
            check_heading_skips: true,
        }
    }
}

/// Entity category of a node in the document dependency graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeKind {
    Heading,
    Bookmark,
    Footnote,
    Endnote,
    Table,
    Figure,
    Equation,
    Hyperlink,
    BinDataAsset,
    Paragraph,
    MissingTarget,
}

impl NodeKind {
    pub const fn key_prefix(self) -> &'static str {
        match self {
            Self::Heading => "heading",
            Self::Bookmark => "bookmark",
            Self::Footnote => "footnote",
            Self::Endnote => "endnote",
            Self::Table => "table",
            Self::Figure => "figure",
            Self::Equation => "equation",
            Self::Hyperlink => "hyperlink",
            Self::BinDataAsset => "bindata",
            Self::Paragraph => "para",
            Self::MissingTarget => "missing",
        }
    }
}

/// Semantic type of a directed edge in the document reference graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EdgeKind {
    BookmarkLink,
    TableCitation,
    FigureCitation,
    EquationCitation,
    SectionCitation,
    FootnoteRef,
    FootnoteCrossRef,
    AssetDependency,
    ExternalHyperlink,
    BrokenLink,
}

/// A vertex in the document reference & dependency graph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    pub kind: NodeKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence_number: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paragraph_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

/// A directed reference/dependency edge between two [`GraphNode`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    pub resolved: bool,
    pub context_snippet: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paragraph_idx: Option<usize>,
}

/// Severity of an integrity finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IntegritySeverity {
    Info,
    Warning,
    Error,
}

/// Specific category of reference-integrity anomaly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IntegrityIssueKind {
    BrokenInternalBookmark,
    DuplicateBookmark,
    EmptyHyperlinkTarget,
    OrphanedFootnote,
    UnreferencedTable,
    UnreferencedFigure,
    UnreferencedEquation,
    DanglingTableCitation,
    DanglingFigureCitation,
    DanglingEquationCitation,
    NumberingGap,
    DuplicateSequenceNumber,
    HeadingLevelSkip,
    CircularCrossReference,
    MissingBinDataAsset,
    UnusedBinDataAsset,
}

/// Single reference-integrity diagnostic with bilingual Korean/English messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityIssue {
    pub code: String,
    pub kind: IntegrityIssueKind,
    pub severity: IntegritySeverity,
    pub message_ko: String,
    pub message_en: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paragraph_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cycle_path: Vec<String>,
}

/// Sequence continuity audit for a numbered entity class (`표`, `그림`, `수식`, `각주`, `미주`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SequenceAudit {
    pub entity_kind: String,
    pub observed_numbers: Vec<u32>,
    pub missing_numbers: Vec<u32>,
    pub duplicate_numbers: Vec<u32>,
    pub out_of_order: bool,
}

/// Complete reference-integrity & dependency graph audit report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RefIntegrityReport {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub issues: Vec<IntegrityIssue>,
    pub sequence_audits: Vec<SequenceAudit>,
    pub cycles: Vec<Vec<String>>,
    pub broken_link_count: usize,
    pub orphan_count: usize,
    pub unreferenced_count: usize,
    pub gap_count: usize,
    pub cycle_count: usize,
    /// Composite integrity score (`0.0..=100.0`).
    pub integrity_score: f64,
    pub counts_by_kind: BTreeMap<String, usize>,
}

impl RefIntegrityReport {
    /// Exports the directed reference graph in Graphviz DOT format.
    pub fn dot_graph(&self) -> String {
        let mut out = String::from("digraph DocumentRefGraph {\n  rankdir=LR;\n");
        for node in &self.nodes {
            let escaped_id = escape_dot(&node.id);
            let escaped_lbl = escape_dot(&node.label);
            let shape = match node.kind {
                NodeKind::Heading => "box",
                NodeKind::Bookmark => "diamond",
                NodeKind::Table => "folder",
                NodeKind::Figure => "note",
                NodeKind::Equation => "ellipse",
                NodeKind::Footnote | NodeKind::Endnote => "tab",
                NodeKind::BinDataAsset => "cylinder",
                NodeKind::MissingTarget => "octagon",
                _ => "oval",
            };
            out.push_str(&format!(
                "  \"{escaped_id}\" [label=\"{escaped_lbl}\", shape={shape}];\n"
            ));
        }
        for edge in &self.edges {
            let from = escape_dot(&edge.from);
            let to = escape_dot(&edge.to);
            let style = if edge.resolved {
                "solid"
            } else {
                "dashed, color=red"
            };
            out.push_str(&format!(
                "  \"{from}\" -> \"{to}\" [label=\"{:?}\", style=\"{style}\"];\n",
                edge.kind
            ));
        }
        out.push_str("}\n");
        out
    }

    /// Exports the directed reference graph as a Mermaid `flowchart LR` diagram.
    pub fn mermaid_graph(&self) -> String {
        let mut out = String::from("flowchart LR\n");
        for node in &self.nodes {
            let mid = sanitize_mermaid_id(&node.id);
            let lbl = node.label.replace('"', "'");
            out.push_str(&format!("  {mid}[\"{lbl}\"]\n"));
        }
        for edge in &self.edges {
            let from = sanitize_mermaid_id(&edge.from);
            let to = sanitize_mermaid_id(&edge.to);
            let arrow = if edge.resolved { "-->" } else { "-.->" };
            out.push_str(&format!("  {from} {arrow}|{:?}| {to}\n", edge.kind));
        }
        out
    }
}

// ============================================================================
// Internal Collector State
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum NumberedKind {
    Table,
    Figure,
    Equation,
    Footnote,
    Endnote,
}

impl NumberedKind {
    const fn label_ko(self) -> &'static str {
        match self {
            Self::Table => "표",
            Self::Figure => "그림",
            Self::Equation => "수식",
            Self::Footnote => "각주",
            Self::Endnote => "미주",
        }
    }

    const fn label_en(self) -> &'static str {
        match self {
            Self::Table => "Table",
            Self::Figure => "Figure",
            Self::Equation => "Equation",
            Self::Footnote => "Footnote",
            Self::Endnote => "Endnote",
        }
    }
}

#[derive(Debug, Clone)]
struct DefinedEntity {
    node_id: String,
    number: u32,
    section_idx: usize,
    paragraph_idx: usize,
    explicit_caption: bool,
    cited_count: usize,
}

#[derive(Debug, Clone)]
struct CitationOccurrence {
    kind: NumberedKind,
    number: u32,
    source_node_id: String,
    section_idx: usize,
    paragraph_idx: usize,
    context_snippet: String,
}

#[derive(Debug, Clone)]
struct PendingHyperlink {
    source_node_id: String,
    raw_target: String,
    display_text: String,
    section_idx: usize,
    paragraph_idx: usize,
}

struct GraphBuilder {
    nodes: BTreeMap<String, GraphNode>,
    edges: Vec<GraphEdge>,
    issues: Vec<IntegrityIssue>,

    // Bookmark name (normalized lower) -> list of (canonical_node_id, sec, para)
    bookmarks: BTreeMap<String, Vec<(String, usize, usize)>>,
    pending_links: Vec<PendingHyperlink>,

    // Numbered entity registries
    tables: Vec<DefinedEntity>,
    figures: Vec<DefinedEntity>,
    equations: Vec<DefinedEntity>,
    footnotes: Vec<DefinedEntity>,
    endnotes: Vec<DefinedEntity>,

    // Body prose citations to resolve after Pass 1
    citations: Vec<CitationOccurrence>,

    // Headings for outline skip & section citation checks
    headings: Vec<(String, u8, Option<u32>, usize, usize)>,

    // BinData registry & usage
    known_bindata: BTreeSet<u16>,
    used_bindata: BTreeSet<u16>,

    // Counters for deterministic IDs
    auto_table_seq: u32,
    auto_figure_seq: u32,
    auto_equation_seq: u32,
    hyperlink_seq: usize,
}

impl GraphBuilder {
    fn new() -> Self {
        Self {
            nodes: BTreeMap::new(),
            edges: Vec::new(),
            issues: Vec::new(),
            bookmarks: BTreeMap::new(),
            pending_links: Vec::new(),
            tables: Vec::new(),
            figures: Vec::new(),
            equations: Vec::new(),
            footnotes: Vec::new(),
            endnotes: Vec::new(),
            citations: Vec::new(),
            headings: Vec::new(),
            known_bindata: BTreeSet::new(),
            used_bindata: BTreeSet::new(),
            auto_table_seq: 0,
            auto_figure_seq: 0,
            auto_equation_seq: 0,
            hyperlink_seq: 0,
        }
    }

    fn ensure_node(&mut self, node: GraphNode) {
        self.nodes.entry(node.id.clone()).or_insert(node);
    }

    fn push_edge(&mut self, edge: GraphEdge) {
        self.edges.push(edge);
    }

    fn next_unique_node_id(&self, base: &str) -> String {
        if !self.nodes.contains_key(base) {
            return base.to_string();
        }
        let mut idx = 2usize;
        loop {
            let cand = format!("{base}#{idx}");
            if !self.nodes.contains_key(&cand) {
                return cand;
            }
            idx += 1;
        }
    }
}

// ============================================================================
// Public Entry Point
// ============================================================================

/// Builds the full document internal reference & dependency graph and audits all broken links,
/// orphaned notes, unreferenced tables/figures, numbering gaps, circular cross-references, and
/// `BinData` asset dependencies.
pub fn analyze_reference_integrity(
    doc: &Document,
    config: &RefIntegrityConfig,
) -> RefIntegrityReport {
    let mut gb = GraphBuilder::new();

    // Register BinData assets from DocInfo
    for item in &doc.doc_info.bin_data {
        gb.known_bindata.insert(item.id);
        let mut meta = BTreeMap::new();
        meta.insert("ext".to_string(), item.ext.clone());
        meta.insert("bytes".to_string(), item.data.len().to_string());
        gb.ensure_node(GraphNode {
            id: format!("bindata:{}", item.id),
            kind: NodeKind::BinDataAsset,
            label: format!("BinData#{} ({}.{})", item.id, item.name, item.ext),
            sequence_number: Some(u32::from(item.id)),
            section_idx: None,
            paragraph_idx: None,
            metadata: meta,
        });
    }

    // Pass 1: Walk every section & paragraph to collect headings, bookmarks, tables, figures,
    // equations, footnotes, hyperlinks, caption definitions, and body citations.
    for (sec_idx, sec) in doc.sections.iter().enumerate() {
        let para_texts: Vec<String> = sec.paragraphs.iter().map(Paragraph::plain_text).collect();

        // Pre-identify caption paragraphs so captions themselves are not misclassified as citations
        let mut caption_para_indices: BTreeSet<usize> = BTreeSet::new();
        let mut active_scope_node: Option<String> = None;

        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let text = para_texts[p_idx].trim();

            // Detect heading node
            if let Some((lvl, sec_num)) = detect_heading_info(doc, p, text) {
                let h_id = format!("heading:{sec_idx}:{p_idx}");
                let mut meta = BTreeMap::new();
                meta.insert("level".to_string(), lvl.to_string());
                gb.ensure_node(GraphNode {
                    id: h_id.clone(),
                    kind: NodeKind::Heading,
                    label: truncate_label(text, 48),
                    sequence_number: sec_num,
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: meta,
                });
                gb.headings
                    .push((h_id.clone(), lvl, sec_num, sec_idx, p_idx));
                active_scope_node = Some(h_id);
            }

            // Detect bookmarks defined in this paragraph first so links inside the same paragraph
            // or subsequent paragraphs under that bookmark associate cleanly with the bookmark scope.
            let mut para_bookmark_ids: Vec<String> = Vec::new();
            for run in &p.runs {
                if let Some(InlineControl::Field(f)) = &run.control
                    && f.kind == FieldKind::Bookmark
                {
                    let bm_name = bookmark_canonical_name(f);
                    if !bm_name.is_empty() {
                        let base_id = format!("bookmark:{bm_name}");
                        let node_id = gb.next_unique_node_id(&base_id);
                        gb.ensure_node(GraphNode {
                            id: node_id.clone(),
                            kind: NodeKind::Bookmark,
                            label: format!("Bookmark: {}", f.name.trim()),
                            sequence_number: None,
                            section_idx: Some(sec_idx),
                            paragraph_idx: Some(p_idx),
                            metadata: BTreeMap::new(),
                        });
                        gb.bookmarks.entry(bm_name).or_default().push((
                            node_id.clone(),
                            sec_idx,
                            p_idx,
                        ));
                        para_bookmark_ids.push(node_id.clone());
                        active_scope_node = Some(node_id);
                    }
                }
            }

            // Source scope node for edges originating from this paragraph
            let source_scope = if let Some(bm_id) = para_bookmark_ids.first() {
                bm_id.clone()
            } else if let Some(ref scope) = active_scope_node {
                scope.clone()
            } else {
                let p_id = format!("para:{sec_idx}:{p_idx}");
                gb.ensure_node(GraphNode {
                    id: p_id.clone(),
                    kind: NodeKind::Paragraph,
                    label: format!("S{sec_idx}:P{p_idx}"),
                    sequence_number: None,
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: BTreeMap::new(),
                });
                p_id
            };

            // Inspect inline controls (tables, pictures, charts, emfs, equations, footnotes, hyperlinks)
            inspect_paragraph_controls(
                &mut gb,
                p,
                &para_texts,
                &mut caption_para_indices,
                sec_idx,
                p_idx,
                &source_scope,
            );
        }

        // Register any remaining standalone caption paragraphs not claimed by an adjacent control
        for (p_idx, raw_text) in para_texts.iter().enumerate() {
            let text = raw_text.trim();
            if !caption_para_indices.contains(&p_idx)
                && let Some((cap_kind, cap_num)) = detect_standalone_caption_definition(text)
            {
                caption_para_indices.insert(p_idx);
                register_standalone_caption_entity(
                    &mut gb, cap_kind, cap_num, text, sec_idx, p_idx,
                );
            }
        }

        // Second sub-pass over section paragraphs for body citations (skipping pure caption defs)
        let mut scope_for_cite: Option<String> = None;
        for (p_idx, p) in sec.paragraphs.iter().enumerate() {
            let text = para_texts[p_idx].trim();
            if let Some((h_id, _, _, _, _)) = gb
                .headings
                .iter()
                .find(|(_, _, _, s, pi)| *s == sec_idx && *pi == p_idx)
            {
                scope_for_cite = Some(h_id.clone());
            }
            // Check if paragraph defines a bookmark
            for run in &p.runs {
                if let Some(InlineControl::Field(f)) = &run.control
                    && f.kind == FieldKind::Bookmark
                {
                    let bm_name = bookmark_canonical_name(f);
                    if let Some(entries) = gb.bookmarks.get(&bm_name)
                        && let Some((id, _, _)) = entries.first()
                    {
                        scope_for_cite = Some(id.clone());
                    }
                }
            }

            if caption_para_indices.contains(&p_idx) || text.is_empty() {
                continue;
            }

            let src_id = scope_for_cite.clone().unwrap_or_else(|| {
                let p_id = format!("para:{sec_idx}:{p_idx}");
                gb.ensure_node(GraphNode {
                    id: p_id.clone(),
                    kind: NodeKind::Paragraph,
                    label: format!("S{sec_idx}:P{p_idx}"),
                    sequence_number: None,
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: BTreeMap::new(),
                });
                p_id
            });

            extract_prose_citations(&mut gb, text, &src_id, sec_idx, p_idx);
        }
    }

    // Pass 2: Audit duplicate bookmarks & resolve hyperlinks
    audit_bookmarks_and_hyperlinks(&mut gb);

    // Pass 3: Resolve body prose citations against defined tables, figures, equations, footnotes
    resolve_citations(&mut gb);

    // Pass 4: Audit unreferenced tables, figures, equations
    if config.check_unreferenced_tables {
        audit_unreferenced_entities(&mut gb, NumberedKind::Table);
    }
    if config.check_unreferenced_figures {
        audit_unreferenced_entities(&mut gb, NumberedKind::Figure);
    }
    if config.check_unreferenced_equations {
        audit_unreferenced_entities(&mut gb, NumberedKind::Equation);
    }

    // Pass 5: Audit numbering sequence gaps & duplicates across all numbered classes
    let mut sequence_audits = Vec::new();
    if config.check_numbering_gaps {
        for kind in [
            NumberedKind::Table,
            NumberedKind::Figure,
            NumberedKind::Equation,
            NumberedKind::Footnote,
            NumberedKind::Endnote,
        ] {
            if let Some(audit) = audit_sequence_continuity(&mut gb, kind) {
                sequence_audits.push(audit);
            }
        }
    }

    // Pass 6: Heading outline level skip detection
    if config.check_heading_skips {
        audit_heading_skips(&mut gb);
    }

    // Pass 7: BinData missing/unused asset audit
    if config.check_bindata_assets {
        audit_unused_bindata(&mut gb);
    }

    // Pass 8: Circular cross-reference detection via Tarjan's SCC
    let mut cycles = Vec::new();
    if config.check_circular_references {
        cycles = detect_reference_cycles(&gb.nodes, &gb.edges);
        for cycle in &cycles {
            let path_display = cycle.join(" -> ");
            gb.issues.push(IntegrityIssue {
                code: "REF-CYCLE-001".to_string(),
                kind: IntegrityIssueKind::CircularCrossReference,
                severity: IntegritySeverity::Error,
                message_ko: format!("순환 상호참조가 감지되었습니다: {path_display}"),
                message_en: format!("Circular cross-reference detected: {path_display}"),
                source_node: cycle.first().cloned(),
                target_node: cycle.last().cloned(),
                section_idx: None,
                paragraph_idx: None,
                cycle_path: cycle.clone(),
            });
        }
    }

    // Assemble final deterministic report & integrity score
    let mut counts_by_kind: BTreeMap<String, usize> = BTreeMap::new();
    for node in gb.nodes.values() {
        *counts_by_kind
            .entry(format!("{:?}", node.kind))
            .or_insert(0) += 1;
    }

    let broken_link_count = gb
        .issues
        .iter()
        .filter(|i| {
            matches!(
                i.kind,
                IntegrityIssueKind::BrokenInternalBookmark
                    | IntegrityIssueKind::EmptyHyperlinkTarget
                    | IntegrityIssueKind::DanglingTableCitation
                    | IntegrityIssueKind::DanglingFigureCitation
                    | IntegrityIssueKind::DanglingEquationCitation
                    | IntegrityIssueKind::MissingBinDataAsset
            )
        })
        .count();

    let orphan_count = gb
        .issues
        .iter()
        .filter(|i| {
            matches!(
                i.kind,
                IntegrityIssueKind::OrphanedFootnote | IntegrityIssueKind::UnusedBinDataAsset
            )
        })
        .count();

    let unreferenced_count = gb
        .issues
        .iter()
        .filter(|i| {
            matches!(
                i.kind,
                IntegrityIssueKind::UnreferencedTable
                    | IntegrityIssueKind::UnreferencedFigure
                    | IntegrityIssueKind::UnreferencedEquation
            )
        })
        .count();

    let gap_count = gb
        .issues
        .iter()
        .filter(|i| {
            matches!(
                i.kind,
                IntegrityIssueKind::NumberingGap
                    | IntegrityIssueKind::DuplicateSequenceNumber
                    | IntegrityIssueKind::HeadingLevelSkip
            )
        })
        .count();

    let cycle_count = cycles.len();

    let mut score = 100.0f64;
    for issue in &gb.issues {
        let penalty = match issue.severity {
            IntegritySeverity::Error => 12.0,
            IntegritySeverity::Warning => 5.0,
            IntegritySeverity::Info => 1.5,
        };
        score -= penalty;
    }
    let integrity_score = ((score.clamp(0.0, 100.0)) * 100.0).round() / 100.0;

    RefIntegrityReport {
        nodes: gb.nodes.into_values().collect(),
        edges: gb.edges,
        issues: gb.issues,
        sequence_audits,
        cycles,
        broken_link_count,
        orphan_count,
        unreferenced_count,
        gap_count,
        cycle_count,
        integrity_score,
        counts_by_kind,
    }
}

// ============================================================================
// Pass 1: Control Inspection & Entity Registration
// ============================================================================

fn inspect_paragraph_controls(
    gb: &mut GraphBuilder,
    p: &Paragraph,
    para_texts: &[String],
    caption_para_indices: &mut BTreeSet<usize>,
    sec_idx: usize,
    p_idx: usize,
    source_scope: &str,
) {
    for run in &p.runs {
        let Some(ctrl) = &run.control else {
            continue;
        };
        match ctrl {
            InlineControl::Table(tbl) => {
                let (seq_num, explicit, cap_idx, cap_label) = find_adjacent_caption(
                    para_texts,
                    p_idx,
                    NumberedKind::Table,
                    &mut gb.auto_table_seq,
                );
                if let Some(ci) = cap_idx {
                    caption_para_indices.insert(ci);
                }
                let base_id = format!("table:{seq_num}");
                let node_id = gb.next_unique_node_id(&base_id);
                let mut meta = BTreeMap::new();
                meta.insert("rows".to_string(), tbl.row_count.to_string());
                meta.insert("cols".to_string(), tbl.col_count.to_string());
                meta.insert("table_id".to_string(), tbl.id.to_string());
                gb.ensure_node(GraphNode {
                    id: node_id.clone(),
                    kind: NodeKind::Table,
                    label: cap_label.unwrap_or_else(|| format!("표 {seq_num}")),
                    sequence_number: Some(seq_num),
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: meta,
                });
                gb.tables.push(DefinedEntity {
                    node_id: node_id.clone(),
                    number: seq_num,
                    section_idx: sec_idx,
                    paragraph_idx: p_idx,
                    explicit_caption: explicit,
                    cited_count: 0,
                });

                // Inspect cells inside table for nested controls (pictures, hyperlinks, footnotes, nested tables)
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            inspect_nested_paragraph_controls(gb, cp, sec_idx, p_idx, &node_id);
                        }
                    }
                }
            }
            InlineControl::Picture(pic) => {
                let (seq_num, explicit, cap_idx, cap_label) =
                    find_figure_caption(para_texts, p_idx, &pic.alt_text, &mut gb.auto_figure_seq);
                if let Some(ci) = cap_idx {
                    caption_para_indices.insert(ci);
                }
                let base_id = format!("figure:{seq_num}");
                let node_id = gb.next_unique_node_id(&base_id);
                let mut meta = BTreeMap::new();
                meta.insert("bin_item_id".to_string(), pic.bin_item_id.to_string());
                if !pic.alt_text.is_empty() {
                    meta.insert("alt_text".to_string(), pic.alt_text.clone());
                }
                gb.ensure_node(GraphNode {
                    id: node_id.clone(),
                    kind: NodeKind::Figure,
                    label: cap_label.unwrap_or_else(|| format!("그림 {seq_num}")),
                    sequence_number: Some(seq_num),
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: meta,
                });
                gb.figures.push(DefinedEntity {
                    node_id: node_id.clone(),
                    number: seq_num,
                    section_idx: sec_idx,
                    paragraph_idx: p_idx,
                    explicit_caption: explicit,
                    cited_count: 0,
                });
                register_bindata_dependency(gb, &node_id, pic.bin_item_id, sec_idx, p_idx);
            }
            InlineControl::Chart(chart) => {
                let (seq_num, explicit, cap_idx, cap_label) =
                    find_figure_caption(para_texts, p_idx, &chart.title, &mut gb.auto_figure_seq);
                if let Some(ci) = cap_idx {
                    caption_para_indices.insert(ci);
                }
                let base_id = format!("figure:{seq_num}");
                let node_id = gb.next_unique_node_id(&base_id);
                let label = cap_label.unwrap_or_else(|| {
                    if chart.title.is_empty() {
                        format!("그림 {seq_num} (차트)")
                    } else {
                        format!("그림 {seq_num}: {}", chart.title)
                    }
                });
                gb.ensure_node(GraphNode {
                    id: node_id.clone(),
                    kind: NodeKind::Figure,
                    label,
                    sequence_number: Some(seq_num),
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: BTreeMap::new(),
                });
                gb.figures.push(DefinedEntity {
                    node_id,
                    number: seq_num,
                    section_idx: sec_idx,
                    paragraph_idx: p_idx,
                    explicit_caption: explicit,
                    cited_count: 0,
                });
            }
            InlineControl::Emf(emf) => {
                let (seq_num, explicit, cap_idx, cap_label) = find_adjacent_caption(
                    para_texts,
                    p_idx,
                    NumberedKind::Figure,
                    &mut gb.auto_figure_seq,
                );
                if let Some(ci) = cap_idx {
                    caption_para_indices.insert(ci);
                }
                let base_id = format!("figure:{seq_num}");
                let node_id = gb.next_unique_node_id(&base_id);
                gb.ensure_node(GraphNode {
                    id: node_id.clone(),
                    kind: NodeKind::Figure,
                    label: cap_label.unwrap_or_else(|| format!("그림 {seq_num} (EMF)")),
                    sequence_number: Some(seq_num),
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: BTreeMap::new(),
                });
                gb.figures.push(DefinedEntity {
                    node_id: node_id.clone(),
                    number: seq_num,
                    section_idx: sec_idx,
                    paragraph_idx: p_idx,
                    explicit_caption: explicit,
                    cited_count: 0,
                });
                register_bindata_dependency(gb, &node_id, emf.bin_item_id, sec_idx, p_idx);
            }
            InlineControl::Equation(eq) => {
                let (seq_num, explicit, cap_idx, cap_label) = find_adjacent_caption(
                    para_texts,
                    p_idx,
                    NumberedKind::Equation,
                    &mut gb.auto_equation_seq,
                );
                if let Some(ci) = cap_idx {
                    caption_para_indices.insert(ci);
                }
                let base_id = format!("equation:{seq_num}");
                let node_id = gb.next_unique_node_id(&base_id);
                let mut meta = BTreeMap::new();
                meta.insert("script".to_string(), truncate_label(&eq.script, 60));
                gb.ensure_node(GraphNode {
                    id: node_id.clone(),
                    kind: NodeKind::Equation,
                    label: cap_label.unwrap_or_else(|| format!("식 ({seq_num})")),
                    sequence_number: Some(seq_num),
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: meta,
                });
                gb.equations.push(DefinedEntity {
                    node_id,
                    number: seq_num,
                    section_idx: sec_idx,
                    paragraph_idx: p_idx,
                    explicit_caption: explicit,
                    cited_count: 0,
                });
            }
            InlineControl::Footnote(fn_obj) => {
                register_footnote_control(gb, fn_obj, source_scope, sec_idx, p_idx);
            }
            InlineControl::Field(f) if f.kind == FieldKind::Hyperlink => {
                register_hyperlink_field(gb, f, source_scope, sec_idx, p_idx);
            }
            InlineControl::TextBox(tb) => {
                for cp in &tb.paragraphs {
                    inspect_nested_paragraph_controls(gb, cp, sec_idx, p_idx, source_scope);
                }
            }
            InlineControl::Shape(sh) => {
                for cp in &sh.paragraphs {
                    inspect_nested_paragraph_controls(gb, cp, sec_idx, p_idx, source_scope);
                }
            }
            _ => {}
        }
    }
}

fn inspect_nested_paragraph_controls(
    gb: &mut GraphBuilder,
    p: &Paragraph,
    sec_idx: usize,
    p_idx: usize,
    parent_scope: &str,
) {
    for run in &p.runs {
        let Some(ctrl) = &run.control else {
            continue;
        };
        match ctrl {
            InlineControl::Picture(pic) => {
                gb.auto_figure_seq += 1;
                let seq_num = gb.auto_figure_seq;
                let node_id = gb.next_unique_node_id(&format!("figure:{seq_num}"));
                gb.ensure_node(GraphNode {
                    id: node_id.clone(),
                    kind: NodeKind::Figure,
                    label: if pic.alt_text.is_empty() {
                        format!("그림 {seq_num}")
                    } else {
                        format!("그림 {seq_num}: {}", truncate_label(&pic.alt_text, 32))
                    },
                    sequence_number: Some(seq_num),
                    section_idx: Some(sec_idx),
                    paragraph_idx: Some(p_idx),
                    metadata: BTreeMap::new(),
                });
                gb.figures.push(DefinedEntity {
                    node_id: node_id.clone(),
                    number: seq_num,
                    section_idx: sec_idx,
                    paragraph_idx: p_idx,
                    explicit_caption: false,
                    cited_count: 0,
                });
                register_bindata_dependency(gb, &node_id, pic.bin_item_id, sec_idx, p_idx);
            }
            InlineControl::Emf(emf) => {
                register_bindata_dependency(gb, parent_scope, emf.bin_item_id, sec_idx, p_idx);
            }
            InlineControl::Footnote(fn_obj) => {
                register_footnote_control(gb, fn_obj, parent_scope, sec_idx, p_idx);
            }
            InlineControl::Field(f) if f.kind == FieldKind::Hyperlink => {
                register_hyperlink_field(gb, f, parent_scope, sec_idx, p_idx);
            }
            InlineControl::Field(f) if f.kind == FieldKind::Bookmark => {
                let bm_name = bookmark_canonical_name(f);
                if !bm_name.is_empty() {
                    let node_id = gb.next_unique_node_id(&format!("bookmark:{bm_name}"));
                    gb.ensure_node(GraphNode {
                        id: node_id.clone(),
                        kind: NodeKind::Bookmark,
                        label: format!("Bookmark: {}", f.name.trim()),
                        sequence_number: None,
                        section_idx: Some(sec_idx),
                        paragraph_idx: Some(p_idx),
                        metadata: BTreeMap::new(),
                    });
                    gb.bookmarks
                        .entry(bm_name)
                        .or_default()
                        .push((node_id, sec_idx, p_idx));
                }
            }
            InlineControl::Table(tbl) => {
                for row in &tbl.rows {
                    for cell in &row.cells {
                        for cp in &cell.paragraphs {
                            inspect_nested_paragraph_controls(gb, cp, sec_idx, p_idx, parent_scope);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn register_footnote_control(
    gb: &mut GraphBuilder,
    fn_obj: &FootnoteObject,
    source_scope: &str,
    sec_idx: usize,
    p_idx: usize,
) {
    let kind = if fn_obj.is_endnote {
        NodeKind::Endnote
    } else {
        NodeKind::Footnote
    };
    let num_kind = if fn_obj.is_endnote {
        NumberedKind::Endnote
    } else {
        NumberedKind::Footnote
    };
    let num = u32::from(fn_obj.number);
    let base_id = format!("{}:{num}", kind.key_prefix());
    let node_id = gb.next_unique_node_id(&base_id);

    let body_text: String = fn_obj
        .paragraphs
        .iter()
        .map(Paragraph::plain_text)
        .collect::<Vec<_>>()
        .join(" ");
    let body_trimmed = body_text.trim();

    gb.ensure_node(GraphNode {
        id: node_id.clone(),
        kind,
        label: format!(
            "{} {num}: {}",
            num_kind.label_ko(),
            truncate_label(body_trimmed, 36)
        ),
        sequence_number: Some(num),
        section_idx: Some(sec_idx),
        paragraph_idx: Some(p_idx),
        metadata: BTreeMap::new(),
    });

    gb.push_edge(GraphEdge {
        from: source_scope.to_string(),
        to: node_id.clone(),
        kind: EdgeKind::FootnoteRef,
        resolved: true,
        context_snippet: truncate_label(body_trimmed, 48),
        section_idx: Some(sec_idx),
        paragraph_idx: Some(p_idx),
    });

    // Orphaned / malformed footnote checks: empty body or zero number
    if body_trimmed.is_empty() || num == 0 {
        let reason_ko = if num == 0 {
            format!("{} 번호가 0으로 유효하지 않습니다.", num_kind.label_ko())
        } else {
            format!(
                "{} {num}의 본문이 비어 있는 고아(orphan) 주석입니다.",
                num_kind.label_ko()
            )
        };
        let reason_en = if num == 0 {
            format!("{} has invalid number 0.", num_kind.label_en())
        } else {
            format!(
                "Orphaned {} #{num} has empty body content.",
                num_kind.label_en()
            )
        };
        gb.issues.push(IntegrityIssue {
            code: "REF-FN-001".to_string(),
            kind: IntegrityIssueKind::OrphanedFootnote,
            severity: IntegritySeverity::Warning,
            message_ko: reason_ko,
            message_en: reason_en,
            source_node: Some(node_id.clone()),
            target_node: None,
            section_idx: Some(sec_idx),
            paragraph_idx: Some(p_idx),
            cycle_path: Vec::new(),
        });
    }

    let entry = DefinedEntity {
        node_id: node_id.clone(),
        number: num,
        section_idx: sec_idx,
        paragraph_idx: p_idx,
        explicit_caption: true,
        cited_count: 1,
    };
    if fn_obj.is_endnote {
        gb.endnotes.push(entry);
    } else {
        gb.footnotes.push(entry);
    }

    // Scan footnote body for cross-references (e.g. footnote -> bookmark or footnote -> another footnote!)
    for fp in &fn_obj.paragraphs {
        for run in &fp.runs {
            if let Some(InlineControl::Field(f)) = &run.control
                && f.kind == FieldKind::Hyperlink
            {
                register_hyperlink_field(gb, f, &node_id, sec_idx, p_idx);
            }
        }
        let fp_text = fp.plain_text();
        extract_prose_citations(gb, &fp_text, &node_id, sec_idx, p_idx);
    }
}

fn register_hyperlink_field(
    gb: &mut GraphBuilder,
    f: &FieldControl,
    source_scope: &str,
    sec_idx: usize,
    p_idx: usize,
) {
    let raw_target = if !f.command.trim().is_empty() {
        f.command.trim().to_string()
    } else if !f.instruction.trim().is_empty() {
        f.instruction.trim().to_string()
    } else {
        String::new()
    };
    let display = if !f.text.trim().is_empty() {
        f.text.trim().to_string()
    } else {
        f.name.trim().to_string()
    };

    gb.pending_links.push(PendingHyperlink {
        source_node_id: source_scope.to_string(),
        raw_target,
        display_text: display,
        section_idx: sec_idx,
        paragraph_idx: p_idx,
    });
}

fn register_bindata_dependency(
    gb: &mut GraphBuilder,
    owner_node_id: &str,
    bin_item_id: u16,
    sec_idx: usize,
    p_idx: usize,
) {
    gb.used_bindata.insert(bin_item_id);
    let target_id = format!("bindata:{bin_item_id}");
    if gb.known_bindata.contains(&bin_item_id) {
        gb.push_edge(GraphEdge {
            from: owner_node_id.to_string(),
            to: target_id,
            kind: EdgeKind::AssetDependency,
            resolved: true,
            context_snippet: format!("bin_item_id={bin_item_id}"),
            section_idx: Some(sec_idx),
            paragraph_idx: Some(p_idx),
        });
    } else {
        let missing_id = format!("missing:bindata:{bin_item_id}");
        gb.ensure_node(GraphNode {
            id: missing_id.clone(),
            kind: NodeKind::MissingTarget,
            label: format!("Missing BinData#{bin_item_id}"),
            sequence_number: Some(u32::from(bin_item_id)),
            section_idx: Some(sec_idx),
            paragraph_idx: Some(p_idx),
            metadata: BTreeMap::new(),
        });
        gb.push_edge(GraphEdge {
            from: owner_node_id.to_string(),
            to: missing_id.clone(),
            kind: EdgeKind::BrokenLink,
            resolved: false,
            context_snippet: format!("Missing BinData#{bin_item_id}"),
            section_idx: Some(sec_idx),
            paragraph_idx: Some(p_idx),
        });
        gb.issues.push(IntegrityIssue {
            code: "REF-BIN-001".to_string(),
            kind: IntegrityIssueKind::MissingBinDataAsset,
            severity: IntegritySeverity::Error,
            message_ko: format!(
                "바이너리 자산(BinData #{bin_item_id})이 문서 리소스 목록에 존재하지 않습니다."
            ),
            message_en: format!(
                "Referenced BinData asset #{bin_item_id} is missing from DocInfo.bin_data."
            ),
            source_node: Some(owner_node_id.to_string()),
            target_node: Some(missing_id),
            section_idx: Some(sec_idx),
            paragraph_idx: Some(p_idx),
            cycle_path: Vec::new(),
        });
    }
}

fn register_standalone_caption_entity(
    gb: &mut GraphBuilder,
    kind: NumberedKind,
    num: u32,
    text: &str,
    sec_idx: usize,
    p_idx: usize,
) {
    let node_kind = match kind {
        NumberedKind::Table => NodeKind::Table,
        NumberedKind::Figure => NodeKind::Figure,
        NumberedKind::Equation => NodeKind::Equation,
        NumberedKind::Footnote => NodeKind::Footnote,
        NumberedKind::Endnote => NodeKind::Endnote,
    };
    let base_id = format!("{}:{num}", node_kind.key_prefix());
    let node_id = gb.next_unique_node_id(&base_id);
    gb.ensure_node(GraphNode {
        id: node_id.clone(),
        kind: node_kind,
        label: truncate_label(text, 48),
        sequence_number: Some(num),
        section_idx: Some(sec_idx),
        paragraph_idx: Some(p_idx),
        metadata: BTreeMap::new(),
    });
    let entity = DefinedEntity {
        node_id,
        number: num,
        section_idx: sec_idx,
        paragraph_idx: p_idx,
        explicit_caption: true,
        cited_count: 0,
    };
    match kind {
        NumberedKind::Table => {
            gb.auto_table_seq = gb.auto_table_seq.max(num);
            gb.tables.push(entity);
        }
        NumberedKind::Figure => {
            gb.auto_figure_seq = gb.auto_figure_seq.max(num);
            gb.figures.push(entity);
        }
        NumberedKind::Equation => {
            gb.auto_equation_seq = gb.auto_equation_seq.max(num);
            gb.equations.push(entity);
        }
        NumberedKind::Footnote => gb.footnotes.push(entity),
        NumberedKind::Endnote => gb.endnotes.push(entity),
    }
}

// ============================================================================
// Pass 2..7: Auditing & Resolution
// ============================================================================

fn audit_bookmarks_and_hyperlinks(gb: &mut GraphBuilder) {
    // 1. Duplicate bookmark check
    let dup_bms: Vec<_> = gb
        .bookmarks
        .iter()
        .filter(|(_, locs)| locs.len() > 1)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    for (name, locs) in dup_bms {
        let (_, sec_idx, p_idx) = locs[1];
        gb.issues.push(IntegrityIssue {
            code: "REF-BM-002".to_string(),
            kind: IntegrityIssueKind::DuplicateBookmark,
            severity: IntegritySeverity::Warning,
            message_ko: format!("중복 책갈피 '{name}'가 {}회 정의되었습니다.", locs.len()),
            message_en: format!(
                "Duplicate bookmark '{name}' is defined {} times.",
                locs.len()
            ),
            source_node: Some(locs[1].0.clone()),
            target_node: Some(locs[0].0.clone()),
            section_idx: Some(sec_idx),
            paragraph_idx: Some(p_idx),
            cycle_path: Vec::new(),
        });
    }

    // 2. Resolve every hyperlink field
    let pending = std::mem::take(&mut gb.pending_links);
    for link in pending {
        let target = link.raw_target.trim();
        if target.is_empty() {
            gb.issues.push(IntegrityIssue {
                code: "REF-LINK-001".to_string(),
                kind: IntegrityIssueKind::EmptyHyperlinkTarget,
                severity: IntegritySeverity::Warning,
                message_ko: format!(
                    "하이퍼링크 '{}'의 대상 URL 또는 책갈피가 비어 있습니다.",
                    link.display_text
                ),
                message_en: format!(
                    "Hyperlink '{}' has an empty target URL or bookmark.",
                    link.display_text
                ),
                source_node: Some(link.source_node_id.clone()),
                target_node: None,
                section_idx: Some(link.section_idx),
                paragraph_idx: Some(link.paragraph_idx),
                cycle_path: Vec::new(),
            });
            continue;
        }

        let lower = target.to_ascii_lowercase();
        let is_external = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("mailto:")
            || lower.starts_with("ftp://")
            || lower.starts_with("tel:");

        if is_external {
            gb.hyperlink_seq += 1;
            let ext_id = format!("hyperlink:{}", gb.hyperlink_seq);
            gb.ensure_node(GraphNode {
                id: ext_id.clone(),
                kind: NodeKind::Hyperlink,
                label: truncate_label(target, 56),
                sequence_number: None,
                section_idx: Some(link.section_idx),
                paragraph_idx: Some(link.paragraph_idx),
                metadata: BTreeMap::new(),
            });
            gb.push_edge(GraphEdge {
                from: link.source_node_id,
                to: ext_id,
                kind: EdgeKind::ExternalHyperlink,
                resolved: true,
                context_snippet: link.display_text,
                section_idx: Some(link.section_idx),
                paragraph_idx: Some(link.paragraph_idx),
            });
            continue;
        }

        // Internal bookmark target (e.g. `#sec_methods`, `bookmark:sec_methods`, or bare bookmark name)
        let bm_key = target
            .trim_start_matches('#')
            .trim_start_matches("bookmark:")
            .trim_start_matches("bm:")
            .trim()
            .to_lowercase();

        if let Some(targets) = gb.bookmarks.get(&bm_key)
            && let Some((target_node_id, _, _)) = targets.first()
        {
            gb.push_edge(GraphEdge {
                from: link.source_node_id,
                to: target_node_id.clone(),
                kind: EdgeKind::BookmarkLink,
                resolved: true,
                context_snippet: link.display_text,
                section_idx: Some(link.section_idx),
                paragraph_idx: Some(link.paragraph_idx),
            });
        } else {
            let missing_id = format!("missing:bookmark:{bm_key}");
            gb.ensure_node(GraphNode {
                id: missing_id.clone(),
                kind: NodeKind::MissingTarget,
                label: format!("Missing Bookmark: #{bm_key}"),
                sequence_number: None,
                section_idx: Some(link.section_idx),
                paragraph_idx: Some(link.paragraph_idx),
                metadata: BTreeMap::new(),
            });
            gb.push_edge(GraphEdge {
                from: link.source_node_id.clone(),
                to: missing_id.clone(),
                kind: EdgeKind::BrokenLink,
                resolved: false,
                context_snippet: format!("{} -> {target}", link.display_text),
                section_idx: Some(link.section_idx),
                paragraph_idx: Some(link.paragraph_idx),
            });
            gb.issues.push(IntegrityIssue {
                code: "REF-BM-001".to_string(),
                kind: IntegrityIssueKind::BrokenInternalBookmark,
                severity: IntegritySeverity::Error,
                message_ko: format!(
                    "깨진 내부 책갈피 링크 감지: '{}' 대상 책갈피('#{bm_key}')를 찾을 수 없습니다.",
                    link.display_text
                ),
                message_en: format!(
                    "Broken internal bookmark link '{}': target bookmark '#{bm_key}' does not exist.",
                    link.display_text
                ),
                source_node: Some(link.source_node_id),
                target_node: Some(missing_id),
                section_idx: Some(link.section_idx),
                paragraph_idx: Some(link.paragraph_idx),
                cycle_path: Vec::new(),
            });
        }
    }
}

fn resolve_citations(gb: &mut GraphBuilder) {
    let citations = std::mem::take(&mut gb.citations);
    for cite in citations {
        let (target_node_opt, edge_kind, dangling_kind, code) = match cite.kind {
            NumberedKind::Table => {
                let target = gb
                    .tables
                    .iter_mut()
                    .find(|e| e.number == cite.number)
                    .map(|e| {
                        e.cited_count += 1;
                        e.node_id.clone()
                    });
                (
                    target,
                    EdgeKind::TableCitation,
                    IntegrityIssueKind::DanglingTableCitation,
                    "REF-TBL-002",
                )
            }
            NumberedKind::Figure => {
                let target = gb
                    .figures
                    .iter_mut()
                    .find(|e| e.number == cite.number)
                    .map(|e| {
                        e.cited_count += 1;
                        e.node_id.clone()
                    });
                (
                    target,
                    EdgeKind::FigureCitation,
                    IntegrityIssueKind::DanglingFigureCitation,
                    "REF-FIG-002",
                )
            }
            NumberedKind::Equation => {
                let target = gb
                    .equations
                    .iter_mut()
                    .find(|e| e.number == cite.number)
                    .map(|e| {
                        e.cited_count += 1;
                        e.node_id.clone()
                    });
                (
                    target,
                    EdgeKind::EquationCitation,
                    IntegrityIssueKind::DanglingEquationCitation,
                    "REF-EQ-002",
                )
            }
            NumberedKind::Footnote => {
                let target = gb
                    .footnotes
                    .iter_mut()
                    .find(|e| e.number == cite.number)
                    .map(|e| {
                        e.cited_count += 1;
                        e.node_id.clone()
                    });
                (
                    target,
                    EdgeKind::FootnoteCrossRef,
                    IntegrityIssueKind::OrphanedFootnote,
                    "REF-FN-002",
                )
            }
            NumberedKind::Endnote => {
                let target = gb
                    .endnotes
                    .iter_mut()
                    .find(|e| e.number == cite.number)
                    .map(|e| {
                        e.cited_count += 1;
                        e.node_id.clone()
                    });
                (
                    target,
                    EdgeKind::FootnoteCrossRef,
                    IntegrityIssueKind::OrphanedFootnote,
                    "REF-FN-003",
                )
            }
        };

        if let Some(target_id) = target_node_opt {
            if target_id != cite.source_node_id {
                gb.push_edge(GraphEdge {
                    from: cite.source_node_id,
                    to: target_id,
                    kind: edge_kind,
                    resolved: true,
                    context_snippet: cite.context_snippet,
                    section_idx: Some(cite.section_idx),
                    paragraph_idx: Some(cite.paragraph_idx),
                });
            }
        } else {
            let missing_id = format!(
                "missing:{}:{}",
                cite.kind.label_en().to_ascii_lowercase(),
                cite.number
            );
            gb.ensure_node(GraphNode {
                id: missing_id.clone(),
                kind: NodeKind::MissingTarget,
                label: format!("Missing {} {}", cite.kind.label_ko(), cite.number),
                sequence_number: Some(cite.number),
                section_idx: Some(cite.section_idx),
                paragraph_idx: Some(cite.paragraph_idx),
                metadata: BTreeMap::new(),
            });
            gb.push_edge(GraphEdge {
                from: cite.source_node_id.clone(),
                to: missing_id.clone(),
                kind: EdgeKind::BrokenLink,
                resolved: false,
                context_snippet: cite.context_snippet,
                section_idx: Some(cite.section_idx),
                paragraph_idx: Some(cite.paragraph_idx),
            });
            let particle = korean_subject_particle_for_num(cite.number);
            gb.issues.push(IntegrityIssue {
                code: code.to_string(),
                kind: dangling_kind,
                severity: IntegritySeverity::Error,
                message_ko: format!(
                    "본문에서 인용한 {} {}{particle} 문서에 존재하지 않습니다.",
                    cite.kind.label_ko(),
                    cite.number
                ),
                message_en: format!(
                    "Dangling citation: {} {} is referenced in body text but does not exist.",
                    cite.kind.label_en(),
                    cite.number
                ),
                source_node: Some(cite.source_node_id),
                target_node: Some(missing_id),
                section_idx: Some(cite.section_idx),
                paragraph_idx: Some(cite.paragraph_idx),
                cycle_path: Vec::new(),
            });
        }
    }
}

fn audit_unreferenced_entities(gb: &mut GraphBuilder, kind: NumberedKind) {
    let list: Vec<DefinedEntity> = match kind {
        NumberedKind::Table => gb.tables.clone(),
        NumberedKind::Figure => gb.figures.clone(),
        NumberedKind::Equation => gb
            .equations
            .iter()
            .filter(|e| e.explicit_caption)
            .cloned()
            .collect(),
        _ => return,
    };

    let (issue_kind, code) = match kind {
        NumberedKind::Table => (IntegrityIssueKind::UnreferencedTable, "REF-TBL-001"),
        NumberedKind::Figure => (IntegrityIssueKind::UnreferencedFigure, "REF-FIG-001"),
        NumberedKind::Equation => (IntegrityIssueKind::UnreferencedEquation, "REF-EQ-001"),
        _ => return,
    };

    for ent in list {
        if ent.cited_count == 0 {
            let particle = korean_subject_particle_for_num(ent.number);
            gb.issues.push(IntegrityIssue {
                code: code.to_string(),
                kind: issue_kind,
                severity: IntegritySeverity::Warning,
                message_ko: format!(
                    "{} {}{particle} 본문에서 인용되지 않음",
                    kind.label_ko(),
                    ent.number
                ),
                message_en: format!(
                    "{} {} is never referenced in the document body.",
                    kind.label_en(),
                    ent.number
                ),
                source_node: Some(ent.node_id),
                target_node: None,
                section_idx: Some(ent.section_idx),
                paragraph_idx: Some(ent.paragraph_idx),
                cycle_path: Vec::new(),
            });
        }
    }
}

fn audit_sequence_continuity(gb: &mut GraphBuilder, kind: NumberedKind) -> Option<SequenceAudit> {
    let entities: Vec<DefinedEntity> = match kind {
        NumberedKind::Table => gb.tables.clone(),
        NumberedKind::Figure => gb.figures.clone(),
        NumberedKind::Equation => gb
            .equations
            .iter()
            .filter(|e| e.explicit_caption)
            .cloned()
            .collect(),
        NumberedKind::Footnote => gb.footnotes.clone(),
        NumberedKind::Endnote => gb.endnotes.clone(),
    };

    if entities.is_empty() {
        return None;
    }

    let observed: Vec<u32> = entities.iter().map(|e| e.number).collect();
    let mut seen: BTreeMap<u32, usize> = BTreeMap::new();
    for &n in &observed {
        *seen.entry(n).or_insert(0) += 1;
    }

    let max_num = observed.iter().copied().max().unwrap_or(0);
    let mut missing = Vec::new();
    if max_num >= 1 {
        for expected in 1..=max_num {
            if !seen.contains_key(&expected) {
                missing.push(expected);
            }
        }
    }

    let duplicates: Vec<u32> = seen
        .iter()
        .filter(|&(_, &c)| c > 1)
        .map(|(&n, _)| n)
        .collect();

    let out_of_order = observed.windows(2).any(|w| w[1] < w[0]);

    if !missing.is_empty() {
        let missing_str = missing
            .iter()
            .map(|n| format!("{} {n}", kind.label_ko()))
            .collect::<Vec<_>>()
            .join(", ");
        let obs_str = observed
            .iter()
            .map(|n| format!("{} {n}", kind.label_ko()))
            .collect::<Vec<_>>()
            .join(", ");
        gb.issues.push(IntegrityIssue {
            code: "REF-SEQ-001".to_string(),
            kind: IntegrityIssueKind::NumberingGap,
            severity: IntegritySeverity::Warning,
            message_ko: format!(
                "{} 번호 누락 감지: [{obs_str}] (누락: {missing_str})",
                kind.label_ko()
            ),
            message_en: format!(
                "{} numbering gap detected: observed {:?}, missing {:?}.",
                kind.label_en(),
                observed,
                missing
            ),
            source_node: entities.first().map(|e| e.node_id.clone()),
            target_node: None,
            section_idx: entities.first().map(|e| e.section_idx),
            paragraph_idx: entities.first().map(|e| e.paragraph_idx),
            cycle_path: Vec::new(),
        });
    }

    for &dup_n in &duplicates {
        gb.issues.push(IntegrityIssue {
            code: "REF-SEQ-002".to_string(),
            kind: IntegrityIssueKind::DuplicateSequenceNumber,
            severity: IntegritySeverity::Error,
            message_ko: format!("{} {dup_n} 번호가 중복 사용되었습니다.", kind.label_ko()),
            message_en: format!("Duplicate {} sequence number {dup_n}.", kind.label_en()),
            source_node: None,
            target_node: None,
            section_idx: None,
            paragraph_idx: None,
            cycle_path: Vec::new(),
        });
    }

    Some(SequenceAudit {
        entity_kind: kind.label_ko().to_string(),
        observed_numbers: observed,
        missing_numbers: missing,
        duplicate_numbers: duplicates,
        out_of_order,
    })
}

fn audit_heading_skips(gb: &mut GraphBuilder) {
    let mut prev_level: Option<u8> = None;
    for (h_id, lvl, _, sec_idx, p_idx) in &gb.headings {
        if let Some(prev) = prev_level
            && *lvl > prev + 1
        {
            gb.issues.push(IntegrityIssue {
                code: "REF-HDG-001".to_string(),
                kind: IntegrityIssueKind::HeadingLevelSkip,
                severity: IntegritySeverity::Warning,
                message_ko: format!(
                    "개요(제목) 계층 건너뜀 감지: H{prev} 다음 바로 H{lvl}이 나타났습니다."
                ),
                message_en: format!(
                    "Heading hierarchy skip detected: H{prev} jumped directly to H{lvl}."
                ),
                source_node: Some(h_id.clone()),
                target_node: None,
                section_idx: Some(*sec_idx),
                paragraph_idx: Some(*p_idx),
                cycle_path: Vec::new(),
            });
        }
        prev_level = Some(*lvl);
    }
}

fn audit_unused_bindata(gb: &mut GraphBuilder) {
    let unused: Vec<u16> = gb
        .known_bindata
        .difference(&gb.used_bindata)
        .copied()
        .collect();
    for id in unused {
        gb.issues.push(IntegrityIssue {
            code: "REF-BIN-002".to_string(),
            kind: IntegrityIssueKind::UnusedBinDataAsset,
            severity: IntegritySeverity::Info,
            message_ko: format!(
                "문서 본문에서 참조되지 않는 미사용 BinData 자산(#{id})이 남아 있습니다."
            ),
            message_en: format!("Unused BinData asset #{id} is not referenced by any control."),
            source_node: Some(format!("bindata:{id}")),
            target_node: None,
            section_idx: None,
            paragraph_idx: None,
            cycle_path: Vec::new(),
        });
    }
}

// ============================================================================
// Circular Cross-Reference Detection (Tarjan's SCC + Cycle Reconstruction)
// ============================================================================

/// Finds deterministic cycles in the directed reference graph using Tarjan's Strongly Connected
/// Components algorithm followed by deterministic cycle extraction per non-trivial SCC.
pub fn detect_reference_cycles(
    nodes: &BTreeMap<String, GraphNode>,
    edges: &[GraphEdge],
) -> Vec<Vec<String>> {
    let mut adj: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for id in nodes.keys() {
        adj.insert(id.as_str(), BTreeSet::new());
    }
    for e in edges {
        if e.resolved {
            adj.entry(e.from.as_str())
                .or_default()
                .insert(e.to.as_str());
        }
    }

    let all_vertices: Vec<&str> = adj.keys().copied().collect();
    let mut index_counter = 0usize;
    let mut indices: BTreeMap<&str, usize> = BTreeMap::new();
    let mut lowlink: BTreeMap<&str, usize> = BTreeMap::new();
    let mut on_stack: BTreeSet<&str> = BTreeSet::new();
    let mut stack: Vec<&str> = Vec::new();
    let mut sccs: Vec<Vec<&str>> = Vec::new();

    for &v in &all_vertices {
        if !indices.contains_key(v) {
            tarjan_dfs(
                v,
                &adj,
                &mut index_counter,
                &mut indices,
                &mut lowlink,
                &mut on_stack,
                &mut stack,
                &mut sccs,
            );
        }
    }

    let mut cycles: Vec<Vec<String>> = Vec::new();
    for mut scc in sccs {
        scc.sort_unstable();
        if scc.len() == 1 {
            let v = scc[0];
            if adj.get(v).is_some_and(|nbrs| nbrs.contains(v)) {
                cycles.push(vec![v.to_string(), v.to_string()]);
            }
            continue;
        }
        // Reconstruct a clean deterministic elementary cycle starting from the lexicographically
        // smallest vertex in the SCC.
        let scc_set: BTreeSet<&str> = scc.iter().copied().collect();
        if let Some(cycle) = trace_cycle_in_scc(scc[0], &scc_set, &adj) {
            cycles.push(cycle);
        }
    }

    cycles.sort();
    cycles
}

#[allow(clippy::too_many_arguments)]
fn tarjan_dfs<'a>(
    v: &'a str,
    adj: &BTreeMap<&'a str, BTreeSet<&'a str>>,
    index_counter: &mut usize,
    indices: &mut BTreeMap<&'a str, usize>,
    lowlink: &mut BTreeMap<&'a str, usize>,
    on_stack: &mut BTreeSet<&'a str>,
    stack: &mut Vec<&'a str>,
    sccs: &mut Vec<Vec<&'a str>>,
) {
    let idx = *index_counter;
    *index_counter += 1;
    indices.insert(v, idx);
    lowlink.insert(v, idx);
    stack.push(v);
    on_stack.insert(v);

    if let Some(neighbors) = adj.get(v) {
        for &w in neighbors {
            if !indices.contains_key(w) {
                tarjan_dfs(
                    w,
                    adj,
                    index_counter,
                    indices,
                    lowlink,
                    on_stack,
                    stack,
                    sccs,
                );
                let lw = lowlink[w];
                let lv = lowlink.get_mut(v).expect("v in lowlink");
                if lw < *lv {
                    *lv = lw;
                }
            } else if on_stack.contains(w) {
                let iw = indices[w];
                let lv = lowlink.get_mut(v).expect("v in lowlink");
                if iw < *lv {
                    *lv = iw;
                }
            }
        }
    }

    if lowlink[v] == indices[v] {
        let mut comp = Vec::new();
        while let Some(w) = stack.pop() {
            on_stack.remove(w);
            comp.push(w);
            if w == v {
                break;
            }
        }
        sccs.push(comp);
    }
}

fn trace_cycle_in_scc<'a>(
    start: &'a str,
    scc_set: &BTreeSet<&'a str>,
    adj: &BTreeMap<&'a str, BTreeSet<&'a str>>,
) -> Option<Vec<String>> {
    // BFS from start's in-SCC neighbors back to start for a shortest clean cycle
    let mut parent: BTreeMap<&'a str, &'a str> = BTreeMap::new();
    let mut queue = std::collections::VecDeque::new();

    if let Some(nbrs) = adj.get(start) {
        for &w in nbrs {
            if scc_set.contains(w) {
                if w == start {
                    return Some(vec![start.to_string(), start.to_string()]);
                }
                parent.insert(w, start);
                queue.push_back(w);
            }
        }
    }

    while let Some(cur) = queue.pop_front() {
        if let Some(nbrs) = adj.get(cur) {
            for &nxt in nbrs {
                if !scc_set.contains(nxt) {
                    continue;
                }
                if nxt == start {
                    let mut back = cur;
                    let mut rev = vec![back.to_string()];
                    while let Some(&p) = parent.get(back) {
                        rev.push(p.to_string());
                        if p == start {
                            break;
                        }
                        back = p;
                    }
                    rev.reverse();
                    rev.push(start.to_string());
                    return Some(rev);
                }
                if !parent.contains_key(nxt) {
                    parent.insert(nxt, cur);
                    queue.push_back(nxt);
                }
            }
        }
    }
    None
}

// ============================================================================
// Caption & Citation Pattern Extractors (Korean + English)
// ============================================================================

fn find_adjacent_caption(
    para_texts: &[String],
    p_idx: usize,
    kind: NumberedKind,
    auto_seq: &mut u32,
) -> (u32, bool, Option<usize>, Option<String>) {
    // Check preceding paragraph first (standard for tables), then following paragraph (standard for figures)
    let candidates = match kind {
        NumberedKind::Table => [p_idx.checked_sub(1), Some(p_idx + 1)],
        _ => [Some(p_idx + 1), p_idx.checked_sub(1)],
    };

    for maybe_idx in candidates {
        if let Some(idx) = maybe_idx
            && let Some(txt) = para_texts.get(idx)
            && let Some((cap_kind, num)) = detect_standalone_caption_definition(txt.trim())
            && cap_kind == kind
        {
            *auto_seq = (*auto_seq).max(num);
            return (num, true, Some(idx), Some(truncate_label(txt.trim(), 48)));
        }
    }

    *auto_seq += 1;
    (*auto_seq, false, None, None)
}

fn find_figure_caption(
    para_texts: &[String],
    p_idx: usize,
    alt_or_title: &str,
    auto_seq: &mut u32,
) -> (u32, bool, Option<usize>, Option<String>) {
    if let Some((NumberedKind::Figure, num)) =
        detect_standalone_caption_definition(alt_or_title.trim())
    {
        *auto_seq = (*auto_seq).max(num);
        return (
            num,
            true,
            None,
            Some(truncate_label(alt_or_title.trim(), 48)),
        );
    }
    find_adjacent_caption(para_texts, p_idx, NumberedKind::Figure, auto_seq)
}

/// Detects whether a paragraph is a caption definition (e.g. `<표 1> 연도별 매출`, `[그림 2] 구성도`,
/// `Table 3: Results`, `식 (1)`). Returns `(kind, number)`.
fn detect_standalone_caption_definition(text: &str) -> Option<(NumberedKind, u32)> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 100 {
        return None;
    }
    // Reject full narrative sentences ending with Korean/English sentence predicates
    if trimmed.ends_with("다.")
        || trimmed.ends_with("요.")
        || trimmed.ends_with("습니다.")
        || trimmed.ends_with("한다.")
        || trimmed.ends_with("참고한다.")
        || trimmed.ends_with("참조.")
    {
        return None;
    }

    let stripped = trimmed
        .trim_start_matches(['<', '[', '(', '「', '【', '■', '▶', '•'])
        .trim();

    if let Some(num) = parse_prefix_number(stripped, &["표", "Table", "TABLE", "table"]) {
        return Some((NumberedKind::Table, num));
    }
    if let Some(num) = parse_prefix_number(
        stripped,
        &["그림", "도표", "Figure", "FIGURE", "Fig.", "Fig", "fig."],
    ) {
        return Some((NumberedKind::Figure, num));
    }
    if let Some(num) = parse_prefix_number(
        stripped,
        &["수식", "식", "Equation", "EQUATION", "Eq.", "Eq"],
    ) {
        return Some((NumberedKind::Equation, num));
    }
    None
}

fn parse_prefix_number(s: &str, prefixes: &[&str]) -> Option<u32> {
    for prefix in prefixes {
        if let Some(rest) = s.strip_prefix(prefix) {
            let after = rest.trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ':' | '.' | '-' | '(' | '[')
            });
            let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty()
                && let Ok(n) = digits.parse::<u32>()
                && n > 0
            {
                return Some(n);
            }
        }
    }
    None
}

/// Scans body prose for citations to tables, figures, equations, and footnotes (`표 1`, `<표 2>`,
/// `Table 3`, `그림 1`, `Figure 2`, `Fig. 2`, `식 (1)`, `수식 2`, `Eq. 1`, `각주 2`, `미주 1`).
fn extract_prose_citations(
    gb: &mut GraphBuilder,
    text: &str,
    source_node_id: &str,
    sec_idx: usize,
    p_idx: usize,
) {
    let patterns: &[(NumberedKind, &[&str])] = &[
        (NumberedKind::Table, &["표", "Table", "TABLE"]),
        (NumberedKind::Figure, &["그림", "Figure", "FIGURE", "Fig."]),
        (NumberedKind::Equation, &["수식", "식", "Equation", "Eq."]),
        (NumberedKind::Footnote, &["각주", "Footnote"]),
        (NumberedKind::Endnote, &["미주", "Endnote"]),
    ];

    let mut emitted_in_para: BTreeSet<(NumberedKind, u32)> = BTreeSet::new();

    for &(kind, keywords) in patterns {
        for &kw in keywords {
            let mut search_from = 0usize;
            while let Some(rel) = text[search_from..].find(kw) {
                let abs = search_from + rel;
                let after_kw = abs + kw.len();

                // Word-boundary check before keyword (avoid matching `대표 1` as `표 1` or `공식 1` as `식 1`)
                let valid_prev = if abs == 0 {
                    true
                } else if let Some(prev_ch) = text[..abs].chars().next_back() {
                    !prev_ch.is_alphanumeric() && !is_hangul_char(prev_ch)
                } else {
                    true
                };

                if valid_prev && after_kw < text.len() {
                    let tail = &text[after_kw..];
                    // Allow optional whitespace and optional opening '(' or '-' or '#'
                    let mut chars = tail.chars().peekable();
                    let mut saw_sep = false;
                    while let Some(&c) = chars.peek() {
                        if c.is_whitespace() || matches!(c, '(' | '-' | '#' | '.') {
                            saw_sep = true;
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    // For Korean `표1` or `그림2`, allow direct digit attachment without space too
                    let allow_direct = !kw.is_ascii() || saw_sep;
                    if allow_direct {
                        let digits: String = chars.take_while(|c| c.is_ascii_digit()).collect();
                        if !digits.is_empty()
                            && let Ok(num) = digits.parse::<u32>()
                            && num > 0
                            && emitted_in_para.insert((kind, num))
                        {
                            gb.citations.push(CitationOccurrence {
                                kind,
                                number: num,
                                source_node_id: source_node_id.to_string(),
                                section_idx: sec_idx,
                                paragraph_idx: p_idx,
                                context_snippet: truncate_label(text, 56),
                            });
                        }
                    }
                }
                search_from = after_kw;
            }
        }
    }
}

fn detect_heading_info(doc: &Document, p: &Paragraph, text: &str) -> Option<(u8, Option<u32>)> {
    let ps = doc.doc_info.para_shape(p.para_shape_id);
    if ps.heading_kind == HeadingKind::Outline {
        let lvl = ps.heading_level.saturating_add(1).min(6);
        let num = extract_leading_section_number(text);
        return Some((lvl, num));
    }
    if let Some(style) = doc.doc_info.styles.iter().find(|s| s.id == p.style_id) {
        let lower = style.english_name.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("heading") {
            let lvl = rest.trim().parse::<u8>().unwrap_or(1).clamp(1, 6);
            return Some((lvl, extract_leading_section_number(text)));
        }
        if style.name.contains("개요") {
            let digits: String = style.name.chars().filter(|c| c.is_ascii_digit()).collect();
            let lvl = digits.parse::<u8>().unwrap_or(1).clamp(1, 6);
            return Some((lvl, extract_leading_section_number(text)));
        }
    }
    None
}

fn extract_leading_section_number(text: &str) -> Option<u32> {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix('제') {
        let d: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !d.is_empty() {
            return d.parse::<u32>().ok();
        }
    }
    let d: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
    if !d.is_empty() && trimmed[d.len()..].starts_with('.') {
        return d.parse::<u32>().ok();
    }
    None
}

fn bookmark_canonical_name(f: &FieldControl) -> String {
    let raw = if !f.name.trim().is_empty() {
        f.name.trim()
    } else if !f.command.trim().is_empty() {
        f.command.trim()
    } else {
        f.text.trim()
    };
    raw.trim_start_matches('#').trim().to_lowercase()
}

fn is_hangul_char(c: char) -> bool {
    let cp = c as u32;
    (0xAC00..=0xD7A3).contains(&cp)
}

/// Returns Korean subject particle `"이"` or `"가"` matching the pronunciation of integer `n`.
fn korean_subject_particle_for_num(n: u32) -> &'static str {
    match n % 10 {
        0 | 1 | 3 | 6 | 7 | 8 => "이",
        _ => "가",
    }
}

fn truncate_label(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn escape_dot(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn sanitize_mermaid_id(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}
