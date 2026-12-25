//! Revision-keyed incremental dirty-region layout & Paint IR cache.
//!
//! Stores per-section paginated [`LayoutPage`] slices, flattened page snapshots, and lazily built
//! [`PageLayerTree`] snapshots keyed by `DocumentCore`'s monotonically increasing `revision: u64`.
//!
//! - When `revision` is unchanged, `get_or_compute_pages` and `get_or_compute_layer_tree` return
//!   an O(1) `Arc::clone` cache hit.
//! - When a mutation registers a fine-grained [`DirtyRegion`] (`Paragraph` or `Section`),
//!   only affected sections are re-paginated and unaffected prefix/section [`PageLayerTree`]s are
//!   reused across revisions.

use crate::model::Document;
use crate::paint::{self, PageLayerTree};
use crate::renderer::pagination::{self, LayoutPage};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// Granular dirty scope tracked per document mutation for incremental re-layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum DirtyRegion {
    /// No pending mutations since the last layout computation.
    #[default]
    Clean,
    /// Mutation scoped to a single paragraph inside a section.
    Paragraph { section: usize, paragraph: usize },
    /// Mutation scoped to an entire section (e.g. header/footer/page setup or structural shift).
    Section { section: usize },
    /// Cross-section or `DocInfo` style/font mutation requiring full document re-layout.
    Full,
}

impl DirtyRegion {
    /// Combines two dirty regions into the tightest conservative covering region.
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Clean, x) | (x, Self::Clean) => x,
            (Self::Full, _) | (_, Self::Full) => Self::Full,
            (
                Self::Paragraph {
                    section: s1,
                    paragraph: p1,
                },
                Self::Paragraph {
                    section: s2,
                    paragraph: p2,
                },
            ) => {
                if s1 == s2 {
                    if p1 == p2 {
                        Self::Paragraph {
                            section: s1,
                            paragraph: p1,
                        }
                    } else {
                        Self::Paragraph {
                            section: s1,
                            paragraph: p1.min(p2),
                        }
                    }
                } else {
                    Self::Full
                }
            }
            (Self::Section { section: s1 }, Self::Section { section: s2 })
            | (Self::Section { section: s1 }, Self::Paragraph { section: s2, .. })
            | (Self::Paragraph { section: s1, .. }, Self::Section { section: s2 }) => {
                if s1 == s2 {
                    Self::Section { section: s1 }
                } else {
                    Self::Full
                }
            }
        }
    }
}

/// Telemetry snapshot describing hit/miss ratios and cached state for [`LayoutCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutCacheStats {
    pub cached_revision: Option<u64>,
    pub page_hits: u64,
    pub page_misses: u64,
    pub tree_hits: u64,
    pub tree_misses: u64,
    pub cached_page_count: usize,
    pub cached_tree_count: usize,
}

/// Extended incremental-relayout telemetry for [`LayoutCache`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncrementalLayoutStats {
    pub incremental_relayouts: u64,
    pub full_relayouts: u64,
    pub reused_section_layouts: u64,
    pub reused_layer_trees: u64,
    pub pending_dirty_region: DirtyRegion,
}

/// Revision-keyed incremental cache holding per-section paginated pages and per-page Paint IR trees.
#[derive(Debug, Clone, Default)]
pub struct LayoutCache {
    revision: Option<u64>,
    pages: Option<Arc<Vec<LayoutPage>>>,
    /// Cached per-section page vectors enabling section-scoped incremental re-layout.
    section_pages: Vec<Vec<LayoutPage>>,
    /// Cached per-page Paint IR trees.
    layer_trees: HashMap<usize, Arc<PageLayerTree>>,
    /// Pending dirty region registered by CQRS mutations since last sync.
    pending_dirty: DirtyRegion,
    /// Page indices dirtied by the most recent revision transition.
    last_dirty_pages: Vec<usize>,
    page_hits: u64,
    page_misses: u64,
    tree_hits: u64,
    tree_misses: u64,
    incremental_relayouts: u64,
    full_relayouts: u64,
    reused_section_layouts: u64,
    reused_layer_trees: u64,
}

impl LayoutCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a fine-grained dirty region for the upcoming revision bump.
    pub fn mark_dirty(&mut self, region: DirtyRegion) {
        self.pending_dirty = self.pending_dirty.merge(region);
    }

    /// Returns the currently pending (unprocessed) dirty region.
    pub fn dirty_region(&self) -> DirtyRegion {
        self.pending_dirty
    }

    /// Returns the page indices invalidated by the most recent re-layout.
    pub fn dirty_pages(&self) -> &[usize] {
        &self.last_dirty_pages
    }

    /// Returns incremental re-layout telemetry counters.
    pub fn incremental_stats(&self) -> IncrementalLayoutStats {
        IncrementalLayoutStats {
            incremental_relayouts: self.incremental_relayouts,
            full_relayouts: self.full_relayouts,
            reused_section_layouts: self.reused_section_layouts,
            reused_layer_trees: self.reused_layer_trees,
            pending_dirty_region: self.pending_dirty,
        }
    }

    /// Manually invalidates all cached pagination and Paint IR entries.
    pub fn clear(&mut self) {
        self.revision = None;
        self.pages = None;
        self.section_pages.clear();
        self.layer_trees.clear();
        self.pending_dirty = DirtyRegion::Full;
        self.last_dirty_pages.clear();
    }

    /// Synchronizes cache state with `revision`, performing incremental section/page
    /// re-layout whenever a scoped [`DirtyRegion`] was recorded and section count matches.
    fn ensure_pages(&mut self, revision: u64, doc: &Document) -> Arc<Vec<LayoutPage>> {
        if self.revision == Some(revision)
            && self.pending_dirty == DirtyRegion::Clean
            && let Some(pages) = &self.pages
        {
            self.page_hits += 1;
            return Arc::clone(pages);
        }

        self.page_misses += 1;

        let effective_dirty =
            if self.revision != Some(revision) && self.pending_dirty == DirtyRegion::Clean {
                // External revision change without explicit dirty hint -> conservative full invalidation.
                DirtyRegion::Full
            } else {
                self.pending_dirty
            };

        let can_incremental = !self.section_pages.is_empty()
            && self.section_pages.len() == doc.sections.len()
            && matches!(
                effective_dirty,
                DirtyRegion::Paragraph { .. } | DirtyRegion::Section { .. }
            );

        if can_incremental {
            let (dirty_sec, dirty_para) = match effective_dirty {
                DirtyRegion::Paragraph { section, paragraph } => (section, Some(paragraph)),
                DirtyRegion::Section { section } => (section, None),
                _ => unreachable!(),
            };

            if dirty_sec < doc.sections.len() {
                self.incremental_relayouts += 1;
                let unchanged_sections = doc.sections.len().saturating_sub(1);
                self.reused_section_layouts += unchanged_sections as u64;

                // Compute starting page index of `dirty_sec` before re-layout.
                let prefix_pages: usize =
                    self.section_pages[..dirty_sec].iter().map(Vec::len).sum();
                let old_sec_pages = std::mem::take(&mut self.section_pages[dirty_sec]);
                let old_sec_len = old_sec_pages.len();

                // Re-paginate ONLY the dirty section.
                let new_sec_pages = paginate_single_section(doc, dirty_sec);
                let new_sec_len = new_sec_pages.len();

                // Determine the first page within `dirty_sec` affected by the edit.
                let local_first_dirty = match dirty_para {
                    Some(para_idx) => {
                        first_affected_page_in_section(&old_sec_pages, &new_sec_pages, para_idx)
                    }
                    None => 0,
                };

                self.section_pages[dirty_sec] = new_sec_pages;

                // Flatten all sections into the unified page vector with contiguous `page_index`.
                let mut flattened = Vec::new();
                let mut page_cursor = 0usize;
                for sec_pages in &self.section_pages {
                    for p in sec_pages {
                        let mut cloned = p.clone();
                        cloned.page_index = page_cursor;
                        flattened.push(cloned);
                        page_cursor += 1;
                    }
                }
                let total_pages = flattened.len();

                // Compute exact dirty page set and preserve unaffected `PageLayerTree` entries!
                let first_dirty_global = prefix_pages + local_first_dirty;
                let mut dirty_set = BTreeSet::new();
                if new_sec_len == old_sec_len {
                    // Section page count unchanged: trailing sections keep their exact page indices!
                    for p in first_dirty_global..(prefix_pages + new_sec_len) {
                        dirty_set.insert(p);
                    }
                } else {
                    // Page count shifted: everything from `first_dirty_global` onward shifted.
                    for p in first_dirty_global..total_pages {
                        dirty_set.insert(p);
                    }
                }

                // Prune dirty or out-of-range layer trees; preserve clean pages.
                let mut kept = 0u64;
                self.layer_trees.retain(|&page_idx, _| {
                    let keep = page_idx < total_pages && !dirty_set.contains(&page_idx);
                    if keep {
                        kept += 1;
                    }
                    keep
                });
                self.reused_layer_trees += kept;

                self.last_dirty_pages = dirty_set.into_iter().collect();
                let computed = Arc::new(flattened);
                self.pages = Some(Arc::clone(&computed));
                self.revision = Some(revision);
                self.pending_dirty = DirtyRegion::Clean;
                return computed;
            }
        }

        // Full re-layout path
        self.full_relayouts += 1;
        self.layer_trees.clear();

        let mut new_section_pages = Vec::with_capacity(doc.sections.len());
        let mut flattened = Vec::new();
        let mut page_cursor = 0usize;

        if doc.sections.len() <= 1 {
            let pages = pagination::paginate_document(doc);
            for mut p in pages {
                p.page_index = page_cursor;
                flattened.push(p);
                page_cursor += 1;
            }
            if !doc.sections.is_empty() {
                new_section_pages.push(flattened.clone());
            }
        } else {
            for s_idx in 0..doc.sections.len() {
                let sp = paginate_single_section(doc, s_idx);
                for p in &sp {
                    let mut cloned = p.clone();
                    cloned.page_index = page_cursor;
                    flattened.push(cloned);
                    page_cursor += 1;
                }
                new_section_pages.push(sp);
            }
        }

        self.last_dirty_pages = (0..flattened.len()).collect();
        self.section_pages = new_section_pages;
        let computed = Arc::new(flattened);
        self.pages = Some(Arc::clone(&computed));
        self.revision = Some(revision);
        self.pending_dirty = DirtyRegion::Clean;
        computed
    }

    /// Returns cached [`LayoutPage`]s for `revision` in O(1) via `Arc::clone`,
    /// or computes/incrementally updates pagination on a cache miss.
    pub fn get_or_compute_pages(&mut self, revision: u64, doc: &Document) -> Arc<Vec<LayoutPage>> {
        self.ensure_pages(revision, doc)
    }

    /// Returns the cached [`PageLayerTree`] for `(revision, page_index)` in O(1) via `Arc::clone`,
    /// building it lazily from the cached [`LayoutPage`] on a cache miss.
    pub fn get_or_compute_layer_tree(
        &mut self,
        revision: u64,
        doc: &Document,
        page_index: usize,
    ) -> Option<Arc<PageLayerTree>> {
        // Ensure pagination is synchronized first (preserves clean page layer trees on incremental updates).
        let pages = if self.revision == Some(revision)
            && self.pending_dirty == DirtyRegion::Clean
            && self.pages.is_some()
        {
            if let Some(tree) = self.layer_trees.get(&page_index) {
                self.tree_hits += 1;
                return Some(Arc::clone(tree));
            }
            self.ensure_pages(revision, doc)
        } else {
            let pages = self.ensure_pages(revision, doc);
            if let Some(tree) = self.layer_trees.get(&page_index) {
                self.tree_hits += 1;
                return Some(Arc::clone(tree));
            }
            pages
        };

        let page = pages.get(page_index)?;
        self.tree_misses += 1;
        let tree = Arc::new(paint::build_page_layer_tree(page, revision));
        self.layer_trees.insert(page_index, Arc::clone(&tree));
        Some(tree)
    }

    /// Returns the cached page count for `revision`, computing pagination only if not yet cached.
    pub fn page_count(&mut self, revision: u64, doc: &Document) -> usize {
        self.get_or_compute_pages(revision, doc).len()
    }

    /// Returns current hit/miss counters and cached entry counts.
    pub fn stats(&self) -> LayoutCacheStats {
        LayoutCacheStats {
            cached_revision: self.revision,
            page_hits: self.page_hits,
            page_misses: self.page_misses,
            tree_hits: self.tree_hits,
            tree_misses: self.tree_misses,
            cached_page_count: self.pages.as_ref().map_or(0, |p| p.len()),
            cached_tree_count: self.layer_trees.len(),
        }
    }
}

/// Paginate a single section slice in isolation using `doc`'s shared `DocInfo`.
fn paginate_single_section(doc: &Document, section_idx: usize) -> Vec<LayoutPage> {
    let mut sec = doc.sections[section_idx].clone();
    sec.index = section_idx;
    let slice_doc = Document {
        format: doc.format,
        version: doc.version,
        summary: doc.summary.clone(),
        doc_info: doc.doc_info.clone(),
        sections: vec![sec],
        unsupported_elements: Vec::new(),
    };
    pagination::paginate_document(&slice_doc)
}

/// Find the earliest page index within a section whose items differ or contain `para_idx`.
fn first_affected_page_in_section(
    old_pages: &[LayoutPage],
    new_pages: &[LayoutPage],
    para_idx: usize,
) -> usize {
    let min_len = old_pages.len().min(new_pages.len());
    for idx in 0..min_len {
        let old_p = &old_pages[idx];
        let new_p = &new_pages[idx];
        if old_p.items.len() != new_p.items.len() || old_p.paint_ops.len() != new_p.paint_ops.len()
        {
            return idx;
        }
        let touches_para = new_p.items.iter().any(|it| {
            let lbl = it.debug_label();
            lbl.contains(&format!("p{para_idx}")) || lbl.contains(&format!("pi={para_idx}"))
        });
        if touches_para {
            return idx;
        }
        // Check structural item boxes equality
        let items_same = old_p.items.iter().zip(new_p.items.iter()).all(|(a, b)| {
            a.kind == b.kind
                && (a.x_px - b.x_px).abs() < 1e-3
                && (a.y_px - b.y_px).abs() < 1e-3
                && (a.width_px - b.width_px).abs() < 1e-3
                && (a.height_px - b.height_px).abs() < 1e-3
        });
        if !items_same {
            return idx;
        }
    }
    min_len.saturating_sub(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document_core::builder::DocumentBuilder;
    use crate::model::Paragraph;
    use std::time::Instant;

    #[test]
    fn cache_hits_at_same_revision_and_invalidates_on_revision_bump() {
        let mut doc = Document::sample_demo();
        let mut cache = LayoutCache::new();

        let p1 = cache.get_or_compute_pages(1, &doc);
        assert_eq!(cache.stats().page_misses, 1);
        assert_eq!(cache.stats().page_hits, 0);

        let p2 = cache.get_or_compute_pages(1, &doc);
        assert!(Arc::ptr_eq(&p1, &p2), "cache hit must return identical Arc");
        assert_eq!(cache.stats().page_hits, 1);

        let t1 = cache.get_or_compute_layer_tree(1, &doc, 0).unwrap();
        let t2 = cache.get_or_compute_layer_tree(1, &doc, 0).unwrap();
        assert!(Arc::ptr_eq(&t1, &t2));
        assert_eq!(cache.stats().tree_misses, 1);
        assert_eq!(cache.stats().tree_hits, 1);
        assert_eq!(t1.revision, 1);

        // Mutate document and bump revision without scoped dirty hint -> full invalidation
        doc.sections[0]
            .paragraphs
            .push(Paragraph::from_text("추가 문단"));
        let p3 = cache.get_or_compute_pages(2, &doc);
        assert!(!Arc::ptr_eq(&p1, &p3));
        assert_eq!(cache.stats().cached_revision, Some(2));
        assert_eq!(cache.stats().page_misses, 2);
        assert_eq!(cache.stats().cached_tree_count, 0);

        let t3 = cache.get_or_compute_layer_tree(2, &doc, 0).unwrap();
        assert_eq!(t3.revision, 2);
        assert_eq!(cache.stats().tree_misses, 2);
    }

    #[test]
    fn dirty_region_reuses_unaffected_sections_and_layer_trees() {
        let mut doc = DocumentBuilder::new()
            .paragraph("Section 0 paragraph")
            .new_section()
            .paragraph("Section 1 paragraph")
            .build();
        let mut cache = LayoutCache::new();

        let pages1 = cache.get_or_compute_pages(1, &doc);
        assert!(pages1.len() >= 2);
        let t_sec0_before = cache.get_or_compute_layer_tree(1, &doc, 0).unwrap();
        let _t_sec1_before = cache.get_or_compute_layer_tree(1, &doc, 1).unwrap();

        // Edit section 1 only, registering a scoped dirty region.
        doc.sections[1].paragraphs[0] = Paragraph::from_text("Section 1 updated!");
        cache.mark_dirty(DirtyRegion::Paragraph {
            section: 1,
            paragraph: 0,
        });

        let _pages2 = cache.get_or_compute_pages(2, &doc);
        assert_eq!(cache.incremental_stats().incremental_relayouts, 1);
        assert_eq!(cache.incremental_stats().reused_section_layouts, 1);
        assert!(!cache.dirty_pages().contains(&0));
        assert!(cache.dirty_pages().contains(&1));

        // Section 0's cached PageLayerTree is reused without rebuilding!
        let t_sec0_after = cache.get_or_compute_layer_tree(2, &doc, 0).unwrap();
        assert!(Arc::ptr_eq(&t_sec0_before, &t_sec0_after));
    }

    #[test]
    fn cached_layout_is_significantly_faster_than_cold_pagination() {
        let mut doc = Document::new_blank();
        doc.sections[0].paragraphs.clear();
        for i in 0..200 {
            doc.sections[0]
                .paragraphs
                .push(Paragraph::from_text(format!(
                    "반복 테스트 문단 #{i}: 클린룸 레이아웃 캐시 성능 검증용 본문 텍스트입니다."
                )));
        }

        let cold_start = Instant::now();
        let mut cold_pages = 0usize;
        for _ in 0..10 {
            cold_pages += pagination::paginate_document(&doc).len();
        }
        let cold_elapsed = cold_start.elapsed();

        let mut cache = LayoutCache::new();
        let _ = cache.get_or_compute_pages(1, &doc); // warmup
        let warm_start = Instant::now();
        let mut warm_pages = 0usize;
        for _ in 0..10 {
            warm_pages += cache.get_or_compute_pages(1, &doc).len();
        }
        let warm_elapsed = warm_start.elapsed();

        assert_eq!(cold_pages, warm_pages);
        assert!(
            warm_elapsed < cold_elapsed,
            "cached layout ({warm_elapsed:?}) should beat cold layout ({cold_elapsed:?})"
        );
    }
}
