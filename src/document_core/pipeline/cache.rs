//! Content-addressed SHA-256 stage artifact cache with a bounded LRU memory ceiling.
//!
//! Prevents redundant re-parsing, re-layout, and re-rendering across batch jobs or DAG
//! branches that share identical templates, source documents, or stage parameters.
//!
//! 100% pure-Rust, lock-safe across native worker threads, and 100% WASM-safe.

use crate::model::{Document, InlineControl, Paragraph};
use crate::paint::resources::{sha256, sha256_hex};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Default bounded memory ceiling for [`StageCache`] (64 MiB).
pub const DEFAULT_STAGE_CACHE_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Default bounded entry count ceiling for [`StageCache`].
pub const DEFAULT_STAGE_CACHE_MAX_ENTRIES: usize = 4_096;

/// Content-addressed 256-bit SHA-256 key uniquely identifying a stage invocation
/// `(stage_tag, input_digest, canonical_params)`.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StageCacheKey([u8; 32]);

impl StageCacheKey {
    /// Creates a [`StageCacheKey`] directly from a raw SHA-256 digest.
    pub const fn from_digest(digest: [u8; 32]) -> Self {
        Self(digest)
    }

    /// Computes a domain-separated SHA-256 key from a stage tag, input content digest,
    /// and canonical parameter bytes.
    pub fn from_parts(stage_tag: &str, input_digest: &[u8; 32], params_bytes: &[u8]) -> Self {
        let mut buf =
            Vec::with_capacity(16 + stage_tag.len() + input_digest.len() + params_bytes.len());
        buf.extend_from_slice(b"hwp2x-stage-v1\0");
        buf.extend_from_slice(&(stage_tag.len() as u64).to_le_bytes());
        buf.extend_from_slice(stage_tag.as_bytes());
        buf.extend_from_slice(input_digest);
        buf.extend_from_slice(&(params_bytes.len() as u64).to_le_bytes());
        buf.extend_from_slice(params_bytes);
        Self(sha256(&buf))
    }

    /// Computes a content-addressed key from raw input bytes and stage parameters.
    pub fn from_raw_input(stage_tag: &str, raw_input: &[u8], params_bytes: &[u8]) -> Self {
        let digest = hash_bytes(raw_input);
        Self::from_parts(stage_tag, &digest, params_bytes)
    }

    /// Returns the underlying 32-byte SHA-256 digest.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Formats this key as a lowercase 64-character hexadecimal string.
    pub fn to_hex(&self) -> String {
        sha256_hex(&self.0)
    }
}

impl fmt::Debug for StageCacheKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StageCacheKey({})", &self.to_hex()[..16])
    }
}

impl fmt::Display for StageCacheKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Computes the deterministic SHA-256 digest of an arbitrary byte slice.
pub fn hash_bytes(data: &[u8]) -> [u8; 32] {
    sha256(data)
}

/// Computes a deterministic content-addressed SHA-256 digest of a canonical [`Document`].
pub fn hash_document(doc: &Document) -> [u8; 32] {
    match serde_json::to_vec(doc) {
        Ok(bytes) => sha256(&bytes),
        Err(_) => {
            let fallback = format!("{doc:?}");
            sha256(fallback.as_bytes())
        }
    }
}

/// Cached stage payload stored in [`StageCache`].
#[derive(Debug, Clone)]
pub enum CachedPayload {
    /// Parsed or transformed canonical [`Document`].
    Document(Box<Document>),
    /// Single binary artifact (e.g. serialized HWP5/HWPX/HML/HTML/Markdown or PDF bytes).
    Bytes(Vec<u8>),
    /// Multi-page binary artifacts (e.g. rendered PNG pages).
    BytePages(Vec<Vec<u8>>),
    /// Multi-page text artifacts (e.g. rendered SVG pages).
    StringPages(Vec<String>),
    /// Single UTF-8 text artifact (e.g. RAG JSONL stream).
    Text(String),
    /// Serialized JSON report payload (e.g. `ValidationReport`, `ThreatReport`).
    Json(String),
}

impl CachedPayload {
    /// Estimates the heap footprint in bytes for bounded LRU memory accounting.
    pub fn estimated_bytes(&self) -> usize {
        const ENTRY_OVERHEAD: usize = 96;
        let payload_bytes = match self {
            Self::Document(doc) => estimate_document_bytes(doc),
            Self::Bytes(b) => b.len(),
            Self::BytePages(pages) => {
                pages.len() * std::mem::size_of::<Vec<u8>>()
                    + pages.iter().map(Vec::len).sum::<usize>()
            }
            Self::StringPages(pages) => {
                pages.len() * std::mem::size_of::<String>()
                    + pages.iter().map(String::len).sum::<usize>()
            }
            Self::Text(s) | Self::Json(s) => s.len(),
        };
        ENTRY_OVERHEAD.saturating_add(payload_bytes)
    }
}

fn estimate_paragraph_bytes(p: &Paragraph) -> usize {
    let mut total = 64usize;
    for run in &p.runs {
        total = total.saturating_add(32 + run.text.len());
        if let Some(ctrl) = &run.control {
            match ctrl {
                InlineControl::Table(tbl) => {
                    total = total.saturating_add(128);
                    for row in &tbl.rows {
                        for cell in &row.cells {
                            total = total.saturating_add(64);
                            if let Some(f) = &cell.formula {
                                total = total.saturating_add(f.len());
                            }
                            for cp in &cell.paragraphs {
                                total = total.saturating_add(estimate_paragraph_bytes(cp));
                            }
                        }
                    }
                }
                InlineControl::Shape(sh) => {
                    total = total.saturating_add(128);
                    for cp in &sh.paragraphs {
                        total = total.saturating_add(estimate_paragraph_bytes(cp));
                    }
                }
                InlineControl::TextBox(tb) => {
                    total = total.saturating_add(96);
                    for cp in &tb.paragraphs {
                        total = total.saturating_add(estimate_paragraph_bytes(cp));
                    }
                }
                InlineControl::Footnote(fn_obj) => {
                    total = total.saturating_add(64);
                    for cp in &fn_obj.paragraphs {
                        total = total.saturating_add(estimate_paragraph_bytes(cp));
                    }
                }
                InlineControl::Equation(eq) => {
                    total = total.saturating_add(64 + eq.script.len());
                }
                InlineControl::Field(fld) => {
                    total = total.saturating_add(64 + fld.name.len() + fld.command.len());
                }
                _ => {
                    total = total.saturating_add(64);
                }
            }
        }
    }
    total
}

fn estimate_document_bytes(doc: &Document) -> usize {
    let mut total = 256usize
        + doc.summary.title.len()
        + doc.summary.author.len()
        + doc.summary.subject.len()
        + doc.summary.keywords.len()
        + doc.doc_info.fonts.len() * 64
        + doc.doc_info.char_shapes.len() * 64
        + doc.doc_info.para_shapes.len() * 64;
    for bin in &doc.doc_info.bin_data {
        total = total.saturating_add(64 + bin.name.len() + bin.data.len());
    }
    for sec in &doc.sections {
        total = total.saturating_add(128);
        for p in &sec.paragraphs {
            total = total.saturating_add(estimate_paragraph_bytes(p));
        }
        for h in &sec.headers {
            for p in &h.paragraphs {
                total = total.saturating_add(estimate_paragraph_bytes(p));
            }
        }
        for f in &sec.footers {
            for p in &f.paragraphs {
                total = total.saturating_add(estimate_paragraph_bytes(p));
            }
        }
        for mp in &sec.master_pages {
            for p in &mp.paragraphs {
                total = total.saturating_add(estimate_paragraph_bytes(p));
            }
        }
    }
    total
}

/// Telemetry snapshot for [`StageCache`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub oversized_skips: u64,
    pub entry_count: usize,
    pub used_bytes: usize,
    pub max_bytes: usize,
    pub max_entries: usize,
}

impl StageCacheStats {
    /// Returns the cache hit ratio in `[0.0, 1.0]` (`0.0` if no lookups occurred).
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits.saturating_add(self.misses);
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }
}

struct CacheEntry {
    payload: CachedPayload,
    size_bytes: usize,
    last_seq: u64,
}

struct StageCacheInner {
    entries: HashMap<StageCacheKey, CacheEntry>,
    lru_order: BTreeMap<u64, StageCacheKey>,
    next_seq: u64,
    used_bytes: usize,
    max_bytes: usize,
    max_entries: usize,
    evictions: u64,
    oversized_skips: u64,
}

impl StageCacheInner {
    fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            lru_order: BTreeMap::new(),
            next_seq: 0,
            used_bytes: 0,
            max_bytes,
            max_entries,
            evictions: 0,
            oversized_skips: 0,
        }
    }

    fn bump_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    fn get(&mut self, key: &StageCacheKey) -> Option<CachedPayload> {
        let old_seq = self.entries.get(key)?.last_seq;
        self.lru_order.remove(&old_seq);
        let new_seq = self.bump_seq();
        if let Some(entry) = self.entries.get_mut(key) {
            entry.last_seq = new_seq;
            self.lru_order.insert(new_seq, *key);
            Some(entry.payload.clone())
        } else {
            None
        }
    }

    fn insert(&mut self, key: StageCacheKey, payload: CachedPayload) -> bool {
        let size_bytes = payload.estimated_bytes();
        if self.max_bytes == 0 || self.max_entries == 0 || size_bytes > self.max_bytes {
            self.oversized_skips = self.oversized_skips.saturating_add(1);
            return false;
        }

        if let Some(existing) = self.entries.remove(&key) {
            self.lru_order.remove(&existing.last_seq);
            self.used_bytes = self.used_bytes.saturating_sub(existing.size_bytes);
        }

        while self.used_bytes.saturating_add(size_bytes) > self.max_bytes
            || self.entries.len() >= self.max_entries
        {
            let Some((_, oldest_key)) = self.lru_order.pop_first() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest_key) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.size_bytes);
                self.evictions = self.evictions.saturating_add(1);
            }
        }

        let seq = self.bump_seq();
        self.used_bytes = self.used_bytes.saturating_add(size_bytes);
        self.lru_order.insert(seq, key);
        self.entries.insert(
            key,
            CacheEntry {
                payload,
                size_bytes,
                last_seq: seq,
            },
        );
        true
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.used_bytes = 0;
    }
}

/// Thread-safe, content-addressed SHA-256 stage artifact cache with strict LRU memory bounds.
pub struct StageCache {
    inner: Mutex<StageCacheInner>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Default for StageCache {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for StageCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = self.stats();
        f.debug_struct("StageCache")
            .field("entry_count", &s.entry_count)
            .field("used_bytes", &s.used_bytes)
            .field("max_bytes", &s.max_bytes)
            .field("hits", &s.hits)
            .field("misses", &s.misses)
            .finish()
    }
}

impl StageCache {
    /// Creates a [`StageCache`] with default limits (64 MiB / 4,096 entries).
    pub fn new() -> Self {
        Self::with_limits(
            DEFAULT_STAGE_CACHE_MAX_BYTES,
            DEFAULT_STAGE_CACHE_MAX_ENTRIES,
        )
    }

    /// Creates a [`StageCache`] bounded by `max_bytes` (with default entry ceiling).
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self::with_limits(max_bytes, DEFAULT_STAGE_CACHE_MAX_ENTRIES)
    }

    /// Creates a [`StageCache`] with explicit memory (`max_bytes`) and entry count bounds.
    pub fn with_limits(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            inner: Mutex::new(StageCacheInner::new(max_bytes, max_entries)),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Looks up `key`, promoting it to most-recently-used on hit.
    pub fn get(&self, key: &StageCacheKey) -> Option<CachedPayload> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(key) {
            Some(payload) => {
                self.hits.fetch_add(1, Ordering::Relaxed);
                Some(payload)
            }
            None => {
                self.misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }

    /// Inserts `payload` under `key`, evicting least-recently-used entries as needed to
    /// stay strictly within `max_bytes` and `max_entries`. Returns `false` if the single
    /// payload exceeds `max_bytes` and was skipped.
    pub fn insert(&self, key: StageCacheKey, payload: CachedPayload) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(key, payload)
    }

    /// Returns `true` if `key` is currently cached (does not alter LRU order or hit stats).
    pub fn contains(&self, key: &StageCacheKey) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.contains_key(key)
    }

    /// Returns the number of currently stored entries.
    pub fn len(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.entries.len()
    }

    /// Returns `true` if no entries are currently cached.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns current estimated memory usage in bytes.
    pub fn used_bytes(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.used_bytes
    }

    /// Returns the configured memory ceiling in bytes.
    pub fn max_bytes(&self) -> usize {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.max_bytes
    }

    /// Evicts all entries from the cache (preserving cumulative telemetry counters).
    pub fn clear(&self) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.clear();
    }

    /// Returns a consistent [`StageCacheStats`] telemetry snapshot.
    pub fn stats(&self) -> StageCacheStats {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        StageCacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
            evictions: guard.evictions,
            oversized_skips: guard.oversized_skips,
            entry_count: guard.entries.len(),
            used_bytes: guard.used_bytes,
            max_bytes: guard.max_bytes,
            max_entries: guard.max_entries,
        }
    }
}
