//! YATA/RGA Sequence & Rich-Text CRDT (`crdt`).
//!
//! Implements a deterministic, WASM-safe Yet Another Transformation Approach (YATA)
//! sequence CRDT with:
//! - Run-length coalesced [`CrdtItem`] blocks and automatic mid-run [`CrdtText::split_item`]
//! - Strong Eventual Consistency (SEC): arbitrary concurrent inserts, tombstones, and
//!   LWW rich-text [`FormatMark`] operations converge to byte-identical text and formatting
//!   regardless of delivery order or duplicate delivery
//! - Out-of-order causal dependency buffering for inserts, deletes, and format marks
//! - [`CrdtDocument`] bridging multi-paragraph + table collaborative documents with
//!   [`Document`] and [`DocumentCore`].

use crate::document_core::DocumentCore;
use crate::model::{
    CharShape, Document, InlineControl, Paragraph, Run, Section, Table, UnderlineKind,
};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;

/// Unique collaborative replica (site/client) identifier.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct ReplicaId(pub u64);

impl fmt::Display for ReplicaId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "R{}", self.0)
    }
}

/// Logical monotonic sequence clock per replica (0-based character/operation counter).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Clock(pub u64);

impl Clock {
    #[inline]
    pub const fn advance(self, delta: u64) -> Self {
        Self(self.0.saturating_add(delta))
    }
}

/// Globally unique identifier for a single character or structural element.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct ItemId {
    pub replica: ReplicaId,
    pub clock: Clock,
}

impl ItemId {
    #[inline]
    pub const fn new(replica: ReplicaId, clock: u64) -> Self {
        Self {
            replica,
            clock: Clock(clock),
        }
    }

    #[inline]
    pub const fn offset(self, delta: u64) -> Self {
        Self {
            replica: self.replica,
            clock: self.clock.advance(delta),
        }
    }
}

/// Version vector mapping each [`ReplicaId`] to its exclusive upper-bound [`Clock`]
/// (i.e. all clocks `0..max_clock` from that replica have been integrated).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateVector {
    pub clocks: BTreeMap<ReplicaId, Clock>,
}

impl StateVector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the exclusive upper-bound clock observed for `replica` (`Clock(0)` if unseen).
    #[inline]
    pub fn get(&self, replica: ReplicaId) -> Clock {
        self.clocks.get(&replica).copied().unwrap_or(Clock(0))
    }

    /// Advances the recorded clock for `replica` to `max(current, next_clock)`.
    pub fn observe(&mut self, replica: ReplicaId, next_clock: Clock) {
        let entry = self.clocks.entry(replica).or_insert(Clock(0));
        if next_clock > *entry {
            *entry = next_clock;
        }
    }

    /// Returns `true` if `id` is strictly below the recorded exclusive upper bound for its replica.
    #[inline]
    pub fn contains(&self, id: ItemId) -> bool {
        id.clock < self.get(id.replica)
    }

    /// Point-wise maximum merge of two state vectors (join-semilattice).
    pub fn merge(&mut self, other: &StateVector) {
        for (&replica, &clock) in &other.clocks {
            self.observe(replica, clock);
        }
    }

    /// Returns `true` if `self` dominates `other` (every clock in `other` is `<=` in `self`).
    pub fn dominates(&self, other: &StateVector) -> bool {
        other
            .clocks
            .iter()
            .all(|(&replica, &clock)| self.get(replica) >= clock)
    }
}

/// Canonical attribute key used for per-attribute LWW resolution of [`FormatMark`]s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum FormatAttrKey {
    Bold = 0,
    Italic = 1,
    Underline = 2,
    Strikeout = 3,
    TextColor = 4,
    FontSizePt10 = 5,
    FontName = 6,
    Link = 7,
}

/// Rich-text character formatting attribute (totally ordered, float-free for deterministic SEC).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FormatAttr {
    Bold(bool),
    Italic(bool),
    Underline(bool),
    Strikeout(bool),
    /// 24-bit RGB color (`0x00RRGGBB`).
    TextColor(u32),
    /// Font size in tenths of a typographic point (e.g., `100` = `10.0pt`).
    FontSizePt10(u16),
    FontName(String),
    Link(Option<String>),
}

impl FormatAttr {
    #[inline]
    pub const fn key(&self) -> FormatAttrKey {
        match self {
            Self::Bold(_) => FormatAttrKey::Bold,
            Self::Italic(_) => FormatAttrKey::Italic,
            Self::Underline(_) => FormatAttrKey::Underline,
            Self::Strikeout(_) => FormatAttrKey::Strikeout,
            Self::TextColor(_) => FormatAttrKey::TextColor,
            Self::FontSizePt10(_) => FormatAttrKey::FontSizePt10,
            Self::FontName(_) => FormatAttrKey::FontName,
            Self::Link(_) => FormatAttrKey::Link,
        }
    }
}

/// Deterministic LWW rich-text formatting mark attached to a [`CrdtItem`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FormatMark {
    /// Lamport-ordered timestamp `(lamport, id.replica, id.clock)` providing a strict total LWW order.
    pub lamport: u64,
    pub id: ItemId,
    pub attr: FormatAttr,
}

impl FormatMark {
    pub fn new(lamport: u64, id: ItemId, attr: FormatAttr) -> Self {
        Self { lamport, id, attr }
    }

    /// Strict total LWW precedence key: higher tuple wins deterministically across all replicas.
    #[inline]
    pub const fn precedence(&self) -> (u64, ReplicaId, Clock) {
        (self.lamport, self.id.replica, self.id.clock)
    }
}

/// Replicated format operation targeting an exact immutable character span `(target_replica, start_clock..start_clock+len)`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct FormatOp {
    pub mark: FormatMark,
    pub target_replica: ReplicaId,
    pub start_clock: Clock,
    pub len: u64,
}

impl FormatOp {
    pub fn new(mark: FormatMark, target_replica: ReplicaId, start_clock: Clock, len: u64) -> Self {
        Self {
            mark,
            target_replica,
            start_clock,
            len,
        }
    }

    #[inline]
    pub const fn end_clock(&self) -> Clock {
        self.start_clock.advance(self.len)
    }
}

/// Replicated delete range (tombstone span) targeting `(replica, start_clock..start_clock+len)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DeleteRange {
    pub replica: ReplicaId,
    pub start_clock: Clock,
    pub len: u64,
}

impl DeleteRange {
    #[inline]
    pub const fn new(replica: ReplicaId, start_clock: Clock, len: u64) -> Self {
        Self {
            replica,
            start_clock,
            len,
        }
    }

    #[inline]
    pub const fn end_clock(self) -> Clock {
        self.start_clock.advance(self.len)
    }
}

/// Resolved rich-text character formatting state derived from a [`CrdtItem`]'s [`FormatMark`]s.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ResolvedFormat {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub text_color: u32,
    pub font_size_pt10: u16,
    pub font_name: Option<String>,
    pub link: Option<String>,
}

impl Default for ResolvedFormat {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            text_color: 0x0000_0000,
            font_size_pt10: 100, // 10.0pt HWP default
            font_name: None,
            link: None,
        }
    }
}

impl ResolvedFormat {
    pub fn from_marks(marks: &[FormatMark]) -> Self {
        let mut out = Self::default();
        for mark in marks {
            match &mark.attr {
                FormatAttr::Bold(v) => out.bold = *v,
                FormatAttr::Italic(v) => out.italic = *v,
                FormatAttr::Underline(v) => out.underline = *v,
                FormatAttr::Strikeout(v) => out.strikeout = *v,
                FormatAttr::TextColor(rgb) => out.text_color = *rgb & 0x00FF_FFFF,
                FormatAttr::FontSizePt10(sz) => out.font_size_pt10 = *sz,
                FormatAttr::FontName(name) => {
                    out.font_name = if name.is_empty() {
                        None
                    } else {
                        Some(name.clone())
                    };
                }
                FormatAttr::Link(url) => out.link = url.clone(),
            }
        }
        out
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Run-length coalesced YATA CRDT item representing `len` consecutive Unicode scalar values
/// created by `id.replica` at clocks `id.clock .. id.clock + len`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrdtItem {
    pub id: ItemId,
    pub origin_left: Option<ItemId>,
    pub origin_right: Option<ItemId>,
    pub content: String,
    /// Character count (`>= 1`). Retained even if `content` is cleared on tombstone compaction.
    pub len: u64,
    pub deleted: bool,
    /// Canonically sorted by [`FormatAttrKey`], at most one winning LWW mark per key.
    pub format_marks: Vec<FormatMark>,
}

impl CrdtItem {
    /// Creates a new live `CrdtItem` from non-empty UTF-8 text.
    pub fn new(
        id: ItemId,
        origin_left: Option<ItemId>,
        origin_right: Option<ItemId>,
        content: impl Into<String>,
    ) -> Self {
        let content = content.into();
        let len = content.chars().count() as u64;
        Self {
            id,
            origin_left,
            origin_right,
            content,
            len,
            deleted: false,
            format_marks: Vec::new(),
        }
    }

    /// Creates a compacted tombstone `CrdtItem` with explicit character length.
    pub fn tombstone(
        id: ItemId,
        origin_left: Option<ItemId>,
        origin_right: Option<ItemId>,
        len: u64,
    ) -> Self {
        Self {
            id,
            origin_left,
            origin_right,
            content: String::new(),
            len,
            deleted: true,
            format_marks: Vec::new(),
        }
    }

    #[inline]
    pub const fn char_len(&self) -> u64 {
        self.len
    }

    #[inline]
    pub const fn visible_len(&self) -> u64 {
        if self.deleted { 0 } else { self.len }
    }

    #[inline]
    pub const fn end_clock(&self) -> Clock {
        self.id.clock.advance(self.len)
    }

    /// Identifier of the final character covered by this run.
    #[inline]
    pub const fn last_id(&self) -> ItemId {
        ItemId {
            replica: self.id.replica,
            clock: Clock(self.id.clock.0 + self.len.saturating_sub(1)),
        }
    }

    /// Returns `true` if `target` falls within this run's `[id.clock .. end_clock())`.
    #[inline]
    pub const fn contains_id(&self, target: ItemId) -> bool {
        target.replica.0 == self.id.replica.0
            && target.clock.0 >= self.id.clock.0
            && target.clock.0 < self.id.clock.0 + self.len
    }

    /// Merges a [`FormatMark`] into `self.format_marks` via deterministic LWW precedence.
    /// Returns `true` if the winning mark set changed.
    pub fn merge_format_mark(&mut self, mark: &FormatMark) -> bool {
        let key = mark.attr.key();
        if let Some(existing) = self.format_marks.iter_mut().find(|m| m.attr.key() == key) {
            if mark.precedence() > existing.precedence() {
                *existing = mark.clone();
                true
            } else {
                false
            }
        } else {
            self.format_marks.push(mark.clone());
            self.format_marks.sort_by_key(|m| m.attr.key());
            true
        }
    }

    /// Splits this item at character offset `offset` (`0 < offset < self.len`),
    /// returning `(left_part, right_part)` while preserving exact YATA origins and marks.
    pub fn split_at(&self, offset: u64) -> Option<(CrdtItem, CrdtItem)> {
        if offset == 0 || offset >= self.len {
            return None;
        }
        let (left_text, right_text) = if self.content.is_empty() {
            (String::new(), String::new())
        } else {
            let byte_idx = char_to_byte_index(&self.content, offset as usize);
            (
                self.content[..byte_idx].to_string(),
                self.content[byte_idx..].to_string(),
            )
        };
        let left = CrdtItem {
            id: self.id,
            origin_left: self.origin_left,
            origin_right: self.origin_right,
            content: left_text,
            len: offset,
            deleted: self.deleted,
            format_marks: self.format_marks.clone(),
        };
        let right = CrdtItem {
            id: self.id.offset(offset),
            origin_left: Some(self.id.offset(offset - 1)),
            origin_right: self.origin_right,
            content: right_text,
            len: self.len - offset,
            deleted: self.deleted,
            format_marks: self.format_marks.clone(),
        };
        Some((left, right))
    }

    /// Returns a suffix slice of this item starting at `offset` (`0 < offset < self.len`).
    pub fn slice_from(&self, offset: u64) -> Option<CrdtItem> {
        self.split_at(offset).map(|(_, right)| right)
    }

    /// Checks whether `next` can be run-length coalesced onto the end of `self`.
    pub fn can_coalesce_with(&self, next: &CrdtItem) -> bool {
        self.id.replica == next.id.replica
            && self.end_clock() == next.id.clock
            && next.origin_left == Some(self.last_id())
            && self.origin_right == next.origin_right
            && self.deleted == next.deleted
            && self.format_marks == next.format_marks
    }

    /// Appends `next` onto `self` (caller must verify `can_coalesce_with`).
    pub fn coalesce_with(&mut self, next: &CrdtItem) {
        if !self.deleted {
            self.content.push_str(&next.content);
        }
        self.len += next.len;
    }

    pub fn resolved_format(&self) -> ResolvedFormat {
        ResolvedFormat::from_marks(&self.format_marks)
    }
}

/// A contiguous run of visible text with uniform resolved rich-text formatting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormattedSpan {
    pub text: String,
    pub format: ResolvedFormat,
}

/// YATA/RGA rich-text sequence CRDT.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrdtText {
    pub replica_id: ReplicaId,
    items: Vec<CrdtItem>,
    state_vector: StateVector,
    lamport_clock: u64,
    /// All known format operations (kept for delta replication & out-of-order application).
    format_ops: BTreeSet<FormatOp>,
    /// Out-of-order items awaiting their `origin_left` / `origin_right` dependencies.
    pending_items: Vec<CrdtItem>,
    /// Delete spans received for clocks not yet integrated.
    pending_deletes: BTreeSet<DeleteRange>,
    /// Format ops waiting for target clocks to arrive.
    pending_formats: BTreeSet<FormatOp>,
}

impl CrdtText {
    pub fn new(replica_id: ReplicaId) -> Self {
        Self {
            replica_id,
            items: Vec::new(),
            state_vector: StateVector::new(),
            lamport_clock: 0,
            format_ops: BTreeSet::new(),
            pending_items: Vec::new(),
            pending_deletes: BTreeSet::new(),
            pending_formats: BTreeSet::new(),
        }
    }

    /// Returns the internal run-length coalesced items slice.
    pub fn items(&self) -> &[CrdtItem] {
        &self.items
    }

    /// Returns the replica's current [`StateVector`].
    pub fn state_vector(&self) -> StateVector {
        self.state_vector.clone()
    }

    /// Returns all known [`FormatOp`]s recorded in this text CRDT.
    pub fn format_ops(&self) -> &BTreeSet<FormatOp> {
        &self.format_ops
    }

    /// Returns current Lamport logical clock.
    pub fn lamport_clock(&self) -> u64 {
        self.lamport_clock
    }

    /// Returns the number of visible (non-deleted) Unicode scalar values.
    pub fn visible_len(&self) -> usize {
        self.items.iter().map(|it| it.visible_len() as usize).sum()
    }

    /// Returns the number of underlying coalesced [`CrdtItem`] blocks (including tombstones).
    pub fn item_count(&self) -> usize {
        self.items.len()
    }

    /// Returns the number of pending out-of-order items awaiting causal dependencies.
    pub fn pending_count(&self) -> usize {
        self.pending_items.len()
    }

    /// Materializes the visible plain text of this CRDT sequence.
    pub fn to_plain_text(&self) -> String {
        let mut out = String::new();
        for item in &self.items {
            if !item.deleted {
                out.push_str(&item.content);
            }
        }
        out
    }

    /// Materializes coalesced visible [`FormattedSpan`]s with resolved rich-text formatting.
    pub fn to_formatted_spans(&self) -> Vec<FormattedSpan> {
        let mut spans: Vec<FormattedSpan> = Vec::new();
        for item in &self.items {
            if item.deleted || item.content.is_empty() {
                continue;
            }
            let fmt = item.resolved_format();
            if let Some(last) = spans.last_mut()
                && last.format == fmt
            {
                last.text.push_str(&item.content);
                continue;
            }
            spans.push(FormattedSpan {
                text: item.content.clone(),
                format: fmt,
            });
        }
        spans
    }

    /// Returns a compact RLE-compressed delete set covering all tombstoned clocks.
    pub fn delete_set(&self) -> Vec<DeleteRange> {
        let mut by_replica: BTreeMap<ReplicaId, Vec<(u64, u64)>> = BTreeMap::new();
        for item in &self.items {
            if item.deleted && item.len > 0 {
                by_replica
                    .entry(item.id.replica)
                    .or_default()
                    .push((item.id.clock.0, item.len));
            }
        }
        for pending in &self.pending_deletes {
            if pending.len > 0 {
                by_replica
                    .entry(pending.replica)
                    .or_default()
                    .push((pending.start_clock.0, pending.len));
            }
        }

        let mut out = Vec::new();
        for (replica, mut ranges) in by_replica {
            ranges.sort_unstable();
            let mut cur: Option<(u64, u64)> = None;
            for (start, len) in ranges {
                match cur {
                    None => cur = Some((start, len)),
                    Some((cs, cl)) => {
                        let cend = cs.saturating_add(cl);
                        let end = start.saturating_add(len);
                        if start <= cend {
                            cur = Some((cs, cend.max(end) - cs));
                        } else {
                            out.push(DeleteRange::new(replica, Clock(cs), cl));
                            cur = Some((start, len));
                        }
                    }
                }
            }
            if let Some((cs, cl)) = cur {
                out.push(DeleteRange::new(replica, Clock(cs), cl));
            }
        }
        out
    }

    /// Splits the item at `block_idx` at character offset `char_offset` (`0 < char_offset < item.len`).
    /// Returns `true` if the split occurred.
    pub fn split_item(&mut self, block_idx: usize, char_offset: u64) -> bool {
        let Some(item) = self.items.get(block_idx) else {
            return false;
        };
        let Some((left, right)) = item.split_at(char_offset) else {
            return false;
        };
        self.items[block_idx] = left;
        self.items.insert(block_idx + 1, right);
        true
    }

    /// Local insert of `text` at visible character offset `pos` (clamped to `visible_len()`).
    /// Returns the created [`CrdtItem`] (or `None` if `text` is empty).
    pub fn insert(&mut self, pos: usize, text: &str) -> Option<CrdtItem> {
        let clock = self.state_vector.get(self.replica_id);
        self.insert_with_clock(pos, text, clock)
    }

    /// Local insert using an explicit starting [`Clock`] (used by [`CrdtDocument`] to maintain
    /// a single non-overlapping clock space across all paragraphs and tables).
    pub fn insert_with_clock(&mut self, pos: usize, text: &str, clock: Clock) -> Option<CrdtItem> {
        if text.is_empty() {
            return None;
        }
        Some(self.insert_non_empty_with_clock(pos, text, clock))
    }

    fn insert_non_empty_with_clock(&mut self, pos: usize, text: &str, clock: Clock) -> CrdtItem {
        let target_pos = pos.min(self.visible_len());
        let (origin_left, origin_right) = self.origins_at_visible_pos(target_pos);
        let item = CrdtItem::new(
            ItemId {
                replica: self.replica_id,
                clock,
            },
            origin_left,
            origin_right,
            text,
        );
        self.lamport_clock = self.lamport_clock.saturating_add(1);
        let integrated = self.integrate_item(item.clone());
        debug_assert!(integrated, "local insert dependencies must exist");
        item
    }

    /// Local delete of `count` visible characters starting at visible character offset `pos`.
    /// Automatically splits mid-run items as needed and returns the resulting [`DeleteRange`]s.
    pub fn delete(&mut self, pos: usize, count: usize) -> Vec<DeleteRange> {
        if count == 0 {
            return Vec::new();
        }
        let spans = self.visible_range_to_item_spans(pos, count);
        let mut ranges = Vec::with_capacity(spans.len());
        for (replica, start_clock, len) in spans {
            let dr = DeleteRange::new(replica, start_clock, len);
            self.apply_delete(dr);
            ranges.push(dr);
        }
        ranges
    }

    /// Local rich-text format application over `count` visible characters starting at `pos`.
    /// Automatically splits mid-run items as needed and returns the generated [`FormatOp`]s.
    pub fn format_range(&mut self, pos: usize, count: usize, attr: FormatAttr) -> Vec<FormatOp> {
        let mut next_clock = self.state_vector.get(self.replica_id).0;
        self.format_range_with_clock(pos, count, attr, &mut next_clock)
    }

    /// Local rich-text format application drawing mark clocks from an external monotonic counter.
    pub fn format_range_with_clock(
        &mut self,
        pos: usize,
        count: usize,
        attr: FormatAttr,
        next_clock: &mut u64,
    ) -> Vec<FormatOp> {
        if count == 0 {
            return Vec::new();
        }
        let spans = self.visible_range_to_item_spans(pos, count);
        if spans.is_empty() {
            return Vec::new();
        }
        let mut ops = Vec::with_capacity(spans.len());
        for (target_replica, start_clock, len) in spans {
            self.lamport_clock = self.lamport_clock.saturating_add(1);
            let op_clock = Clock(*next_clock);
            *next_clock = next_clock.saturating_add(1);
            self.state_vector
                .observe(self.replica_id, op_clock.advance(1));
            let mark = FormatMark::new(
                self.lamport_clock,
                ItemId {
                    replica: self.replica_id,
                    clock: op_clock,
                },
                attr.clone(),
            );
            let op = FormatOp::new(mark, target_replica, start_clock, len);
            self.apply_format_op(op.clone());
            ops.push(op);
        }
        ops
    }

    /// Integrates a remote or local [`CrdtItem`] using exact YATA conflict resolution.
    ///
    /// Guarantees Strong Eventual Consistency (SEC), idempotency, partial-overlap trimming,
    /// and out-of-order causal dependency buffering.
    /// Returns `true` if integrated now (or already present), `false` if buffered pending dependencies.
    pub fn integrate_item(&mut self, raw_item: CrdtItem) -> bool {
        if raw_item.len == 0 {
            return true;
        }
        // Trim any already-integrated prefix (handles partial overlap / duplicate delivery).
        let Some(item) = self.trim_integrated_prefix(raw_item) else {
            return true;
        };

        // Causal dependency check: both origin_left and origin_right must be present.
        if let Some(ol) = item.origin_left
            && !self.contains_item_id(ol)
        {
            self.buffer_pending_item(item);
            return false;
        }
        if let Some(or_id) = item.origin_right
            && !self.contains_item_id(or_id)
        {
            self.buffer_pending_item(item);
            return false;
        }

        // Ensure clean block boundaries for origin_left and origin_right before scanning.
        let left_idx = match item.origin_left {
            Some(ol) => match self.ensure_split_after(ol) {
                Some(idx) => Some(idx),
                None => {
                    self.buffer_pending_item(item);
                    return false;
                }
            },
            None => None,
        };
        let right_idx = match item.origin_right {
            Some(or_id) => match self.ensure_split_before(or_id) {
                Some(idx) => idx,
                None => {
                    self.buffer_pending_item(item);
                    return false;
                }
            },
            None => self.items.len(),
        };

        // Exact YATA conflict-resolution scan (Nicolaescu et al. / Yjs total order).
        let my_left: isize = match left_idx {
            Some(idx) => idx as isize,
            None => -1,
        };
        let scan_start = (my_left + 1) as usize;
        let mut dest_idx = scan_start;
        let mut conflicting: HashSet<usize> = HashSet::new();
        let mut before_origin: HashSet<usize> = HashSet::new();

        for o_idx in scan_start..right_idx {
            before_origin.insert(o_idx);
            conflicting.insert(o_idx);

            let o = &self.items[o_idx];
            if o.origin_left == item.origin_left {
                // Direct concurrent sibling sharing the exact same origin_left.
                if o.id.replica < item.id.replica {
                    dest_idx = o_idx + 1;
                    conflicting.clear();
                } else if o.origin_right == item.origin_right {
                    // Same left and right origins and `item` wins the tie-break: stop scanning.
                    break;
                }
            } else if let Some(o_left_id) = o.origin_left
                && let Some(o_left_idx) = self.find_block_index(o_left_id)
                && before_origin.contains(&o_left_idx)
            {
                // `o`'s left origin lies inside the scan window; keep `o` left of `item`
                // whenever its origin was already accepted to the left of `item`.
                if !conflicting.contains(&o_left_idx) {
                    dest_idx = o_idx + 1;
                    conflicting.clear();
                }
            } else {
                // `o`'s left origin lies strictly left of `item.origin_left`: YATA no-crossing stop.
                break;
            }
        }

        self.state_vector.observe(item.id.replica, item.end_clock());
        self.items.insert(dest_idx, item);

        // Apply any buffered deletes/format ops that targeted this newly arrived item.
        self.apply_pending_modifiers();
        let _ = self.coalesce_around(dest_idx);

        // Drain any pending items unblocked by this insertion.
        self.drain_pending_items();
        true
    }

    /// Applies a replicated [`DeleteRange`] tombstone (splitting mid-run items as needed).
    /// Idempotent and order-independent; missing clocks are buffered until they arrive.
    pub fn apply_delete(&mut self, range: DeleteRange) {
        if range.len == 0 {
            return;
        }
        let target_start = range.start_clock.0;
        let target_end = range.end_clock().0;
        let mut covered_chars = 0u64;

        let mut idx = 0;
        while idx < self.items.len() {
            let item = &self.items[idx];
            if item.id.replica != range.replica {
                idx += 1;
                continue;
            }
            let it_start = item.id.clock.0;
            let it_end = item.end_clock().0;
            if it_end <= target_start || it_start >= target_end {
                idx += 1;
                continue;
            }

            // Split off unaffected prefix if needed.
            if it_start < target_start {
                let split_off = target_start - it_start;
                self.split_item(idx, split_off);
                idx += 1;
                continue;
            }
            // Split off unaffected suffix if needed.
            if it_end > target_end {
                let split_off = target_end - it_start;
                self.split_item(idx, split_off);
            }

            let cur = &mut self.items[idx];
            cur.deleted = true;
            cur.content.clear();
            covered_chars += cur.len;
            idx = self.coalesce_around(idx) + 1;
        }

        if covered_chars < range.len {
            self.pending_deletes.insert(range);
        }
    }

    /// Applies a replicated [`FormatOp`] over `(target_replica, start_clock..end_clock)`.
    /// Idempotent, commutative (LWW), and buffers automatically if target clocks haven't arrived yet.
    pub fn apply_format_op(&mut self, op: FormatOp) {
        if op.len == 0 {
            return;
        }
        self.lamport_clock = self.lamport_clock.max(op.mark.lamport);
        self.state_vector
            .observe(op.mark.id.replica, op.mark.id.clock.advance(1));
        self.format_ops.insert(op.clone());

        let target_start = op.start_clock.0;
        let target_end = op.end_clock().0;
        let mut covered_chars = 0u64;

        let mut idx = 0;
        while idx < self.items.len() {
            let item = &self.items[idx];
            if item.id.replica != op.target_replica {
                idx += 1;
                continue;
            }
            let it_start = item.id.clock.0;
            let it_end = item.end_clock().0;
            if it_end <= target_start || it_start >= target_end {
                idx += 1;
                continue;
            }
            if it_start < target_start {
                let split_off = target_start - it_start;
                self.split_item(idx, split_off);
                idx += 1;
                continue;
            }
            if it_end > target_end {
                let split_off = target_end - it_start;
                self.split_item(idx, split_off);
            }

            let cur = &mut self.items[idx];
            cur.merge_format_mark(&op.mark);
            covered_chars += cur.len;
            idx = self.coalesce_around(idx) + 1;
        }

        if covered_chars < op.len {
            self.pending_formats.insert(op);
        }
    }

    /// Computes delta items, delete ranges, and format ops missing from `remote_sv`.
    pub fn diff_since(
        &self,
        remote_sv: &StateVector,
    ) -> (Vec<CrdtItem>, Vec<DeleteRange>, Vec<FormatOp>) {
        let mut missing_items = Vec::new();
        for item in &self.items {
            let remote_clock = remote_sv.get(item.id.replica).0;
            let it_start = item.id.clock.0;
            let it_end = item.end_clock().0;
            if it_end <= remote_clock {
                continue;
            }
            if it_start < remote_clock {
                if let Some(suffix) = item.slice_from(remote_clock - it_start) {
                    missing_items.push(suffix);
                }
            } else {
                missing_items.push(item.clone());
            }
        }
        let deletes = self.delete_set();
        let formats: Vec<FormatOp> = self
            .format_ops
            .iter()
            .filter(|op| op.mark.id.clock >= remote_sv.get(op.mark.id.replica))
            .cloned()
            .collect();
        (missing_items, deletes, formats)
    }

    /// Merges all state from another `CrdtText` into `self` (state-based sync convenience).
    pub fn merge_from(&mut self, other: &CrdtText) {
        let (items, deletes, formats) = other.diff_since(&self.state_vector);
        for item in items {
            self.integrate_item(item);
        }
        for dr in deletes {
            self.apply_delete(dr);
        }
        for fmt in formats {
            self.apply_format_op(fmt);
        }
    }

    // --- Internal helpers ---

    fn contains_item_id(&self, target: ItemId) -> bool {
        self.find_block_index(target).is_some()
    }

    fn find_block_index(&self, target: ItemId) -> Option<usize> {
        self.items.iter().position(|it| it.contains_id(target))
    }

    fn trim_integrated_prefix(&self, mut item: CrdtItem) -> Option<CrdtItem> {
        let mut skip = 0u64;
        while skip < item.len && self.contains_item_id(item.id.offset(skip)) {
            skip += 1;
        }
        if skip == item.len {
            return None;
        }
        if skip > 0 {
            item = item.slice_from(skip)?;
        }
        let mut keep = 0u64;
        while keep < item.len && !self.contains_item_id(item.id.offset(keep)) {
            keep += 1;
        }
        if keep == 0 {
            return None;
        }
        if keep < item.len {
            let (left, _) = item.split_at(keep)?;
            return Some(left);
        }
        Some(item)
    }

    fn buffer_pending_item(&mut self, item: CrdtItem) {
        if !self
            .pending_items
            .iter()
            .any(|p| p.id == item.id && p.len == item.len)
        {
            self.pending_items.push(item);
        }
    }

    fn drain_pending_items(&mut self) {
        loop {
            let mut progressed = false;
            let mut remaining = Vec::new();
            let batch = std::mem::take(&mut self.pending_items);
            for item in batch {
                let left_ready = item.origin_left.is_none_or(|ol| self.contains_item_id(ol));
                let right_ready = item
                    .origin_right
                    .is_none_or(|or_id| self.contains_item_id(or_id));
                if left_ready && right_ready {
                    progressed = true;
                    let _ = self.integrate_item(item);
                } else {
                    remaining.push(item);
                }
            }
            for item in remaining {
                self.buffer_pending_item(item);
            }
            if !progressed {
                break;
            }
        }
    }

    fn apply_pending_modifiers(&mut self) {
        let pending_dels: Vec<DeleteRange> = std::mem::take(&mut self.pending_deletes)
            .into_iter()
            .collect();
        for dr in pending_dels {
            self.apply_delete(dr);
        }
        let pending_fmts: Vec<FormatOp> = std::mem::take(&mut self.pending_formats)
            .into_iter()
            .collect();
        for op in pending_fmts {
            self.apply_format_op(op);
        }
    }

    fn ensure_split_after(&mut self, id: ItemId) -> Option<usize> {
        let idx = self.find_block_index(id)?;
        let item = &self.items[idx];
        let offset = (id.clock.0 - item.id.clock.0) + 1;
        if offset < item.len {
            self.split_item(idx, offset);
        }
        Some(idx)
    }

    fn ensure_split_before(&mut self, id: ItemId) -> Option<usize> {
        let idx = self.find_block_index(id)?;
        let item = &self.items[idx];
        let offset = id.clock.0 - item.id.clock.0;
        if offset > 0 {
            self.split_item(idx, offset);
            Some(idx + 1)
        } else {
            Some(idx)
        }
    }

    fn origins_at_visible_pos(&self, pos: usize) -> (Option<ItemId>, Option<ItemId>) {
        let mut seen = 0usize;
        let mut prev_visible_id: Option<ItemId> = None;

        for (idx, item) in self.items.iter().enumerate() {
            if item.deleted {
                continue;
            }
            let vlen = item.len as usize;
            if pos == seen {
                let ol = if idx > 0 {
                    Some(self.items[idx - 1].last_id())
                } else {
                    None
                };
                return (ol, Some(item.id));
            }
            if pos < seen + vlen {
                let offset = (pos - seen) as u64;
                let ol = Some(item.id.offset(offset - 1));
                let or_id = Some(item.id.offset(offset));
                return (ol, or_id);
            }
            seen += vlen;
            prev_visible_id = Some(item.last_id());
        }

        let ol = self.items.last().map(CrdtItem::last_id).or(prev_visible_id);
        (ol, None)
    }

    fn visible_range_to_item_spans(
        &self,
        pos: usize,
        count: usize,
    ) -> Vec<(ReplicaId, Clock, u64)> {
        let mut out = Vec::new();
        let mut seen = 0usize;
        let end_pos = pos.saturating_add(count);

        for item in &self.items {
            if item.deleted {
                continue;
            }
            let vlen = item.len as usize;
            let it_end = seen + vlen;
            if it_end <= pos {
                seen = it_end;
                continue;
            }
            if seen >= end_pos {
                break;
            }
            let take_start = pos.saturating_sub(seen) as u64;
            let take_end = (end_pos.min(it_end) - seen) as u64;
            if take_end > take_start {
                out.push((
                    item.id.replica,
                    item.id.clock.advance(take_start),
                    take_end - take_start,
                ));
            }
            seen = it_end;
        }
        out
    }

    /// Coalesces compatible adjacent runs around `idx`, returning the final index of the run.
    fn coalesce_around(&mut self, mut idx: usize) -> usize {
        if idx >= self.items.len() {
            return idx;
        }
        if idx + 1 < self.items.len() && self.items[idx].can_coalesce_with(&self.items[idx + 1]) {
            let right = self.items.remove(idx + 1);
            self.items[idx].coalesce_with(&right);
        }
        if idx > 0 && self.items[idx - 1].can_coalesce_with(&self.items[idx]) {
            let cur = self.items.remove(idx);
            idx -= 1;
            self.items[idx].coalesce_with(&cur);
        }
        idx
    }
}

/// Ordered sequence of unique [`ItemId`] tokens managed by the same YATA conflict-resolution
/// semantics (used for paragraph ordering, table row ordering, and table column ordering).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrdtIdSeq {
    pub replica_id: ReplicaId,
    inner: CrdtText,
}

impl CrdtIdSeq {
    pub fn new(replica_id: ReplicaId) -> Self {
        Self {
            replica_id,
            inner: CrdtText::new(replica_id),
        }
    }

    /// Inserts a new unique ID at visible index `pos`, returning its [`ItemId`] and raw [`CrdtItem`].
    pub fn insert_at(&mut self, pos: usize) -> (ItemId, CrdtItem) {
        let clock = self.inner.state_vector.get(self.inner.replica_id);
        self.insert_at_with_clock(pos, clock)
    }

    /// Inserts a new unique ID at visible index `pos` using an explicit [`Clock`].
    pub fn insert_at_with_clock(&mut self, pos: usize, clock: Clock) -> (ItemId, CrdtItem) {
        let item = self
            .inner
            .insert_non_empty_with_clock(pos, "\u{2022}", clock);
        (item.id, item)
    }

    /// Tombstones the visible ID at `pos`.
    pub fn delete_at(&mut self, pos: usize) -> Option<DeleteRange> {
        self.inner.delete(pos, 1).into_iter().next()
    }

    /// Integrates a remote ID item.
    pub fn integrate(&mut self, item: CrdtItem) -> bool {
        self.inner.integrate_item(item)
    }

    /// Applies a remote delete range.
    pub fn apply_delete(&mut self, range: DeleteRange) {
        self.inner.apply_delete(range);
    }

    /// Returns all currently live (non-deleted) [`ItemId`]s in converged YATA order.
    pub fn visible_ids(&self) -> Vec<ItemId> {
        let mut out = Vec::new();
        for item in self.inner.items() {
            if item.deleted {
                continue;
            }
            for offset in 0..item.len {
                out.push(item.id.offset(offset));
            }
        }
        out
    }

    pub fn visible_len(&self) -> usize {
        self.inner.visible_len()
    }

    pub fn inner(&self) -> &CrdtText {
        &self.inner
    }

    pub fn inner_mut(&mut self) -> &mut CrdtText {
        &mut self.inner
    }

    pub fn merge_from(&mut self, other: &CrdtIdSeq) {
        self.inner.merge_from(&other.inner);
    }
}

/// Collaborative paragraph node backed by a [`CrdtText`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrdtParagraph {
    pub id: ItemId,
    pub text: CrdtText,
    pub para_shape_id: u16,
    pub style_id: u16,
}

impl CrdtParagraph {
    pub fn new(id: ItemId, replica_id: ReplicaId) -> Self {
        Self {
            id,
            text: CrdtText::new(replica_id),
            para_shape_id: 0,
            style_id: 0,
        }
    }
}

/// Collaborative table node whose row order, column order, and cell contents are all YATA CRDTs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrdtTable {
    pub id: ItemId,
    pub table_num: u32,
    pub row_order: CrdtIdSeq,
    pub col_order: CrdtIdSeq,
    pub cells: BTreeMap<(ItemId, ItemId), CrdtText>,
}

impl CrdtTable {
    pub fn new(id: ItemId, table_num: u32, replica_id: ReplicaId) -> Self {
        Self {
            id,
            table_num,
            row_order: CrdtIdSeq::new(replica_id),
            col_order: CrdtIdSeq::new(replica_id),
            cells: BTreeMap::new(),
        }
    }

    pub fn insert_row(&mut self, row_pos: usize) -> ItemId {
        let (row_id, _) = self.row_order.insert_at(row_pos);
        self.ensure_row_cells(row_id);
        row_id
    }

    pub fn insert_row_with_clock(&mut self, row_pos: usize, clock: Clock) -> ItemId {
        let (row_id, _) = self.row_order.insert_at_with_clock(row_pos, clock);
        self.ensure_row_cells(row_id);
        row_id
    }

    fn ensure_row_cells(&mut self, row_id: ItemId) {
        for col_id in self.col_order.visible_ids() {
            self.cells
                .entry((row_id, col_id))
                .or_insert_with(|| CrdtText::new(self.row_order.replica_id));
        }
    }

    pub fn delete_row(&mut self, row_pos: usize) -> Option<DeleteRange> {
        self.row_order.delete_at(row_pos)
    }

    pub fn insert_col(&mut self, col_pos: usize) -> ItemId {
        let (col_id, _) = self.col_order.insert_at(col_pos);
        self.ensure_col_cells(col_id);
        col_id
    }

    pub fn insert_col_with_clock(&mut self, col_pos: usize, clock: Clock) -> ItemId {
        let (col_id, _) = self.col_order.insert_at_with_clock(col_pos, clock);
        self.ensure_col_cells(col_id);
        col_id
    }

    fn ensure_col_cells(&mut self, col_id: ItemId) {
        for row_id in self.row_order.visible_ids() {
            self.cells
                .entry((row_id, col_id))
                .or_insert_with(|| CrdtText::new(self.col_order.replica_id));
        }
    }

    pub fn delete_col(&mut self, col_pos: usize) -> Option<DeleteRange> {
        self.col_order.delete_at(col_pos)
    }

    pub fn row_count(&self) -> usize {
        self.row_order.visible_len()
    }

    pub fn col_count(&self) -> usize {
        self.col_order.visible_len()
    }

    /// Returns mutable access to the cell CRDT at visible `(row_pos, col_pos)`.
    pub fn cell_text_mut(&mut self, row_pos: usize, col_pos: usize) -> Option<&mut CrdtText> {
        let row_id = *self.row_order.visible_ids().get(row_pos)?;
        let col_id = *self.col_order.visible_ids().get(col_pos)?;
        let replica = self.row_order.replica_id;
        Some(
            self.cells
                .entry((row_id, col_id))
                .or_insert_with(|| CrdtText::new(replica)),
        )
    }

    /// Returns plain text of visible cell `(row_pos, col_pos)`.
    pub fn cell_plain_text(&self, row_pos: usize, col_pos: usize) -> Option<String> {
        let row_id = *self.row_order.visible_ids().get(row_pos)?;
        let col_id = *self.col_order.visible_ids().get(col_pos)?;
        Some(
            self.cells
                .get(&(row_id, col_id))
                .map(CrdtText::to_plain_text)
                .unwrap_or_default(),
        )
    }

    pub fn merge_from(&mut self, other: &CrdtTable) {
        self.row_order.merge_from(&other.row_order);
        self.col_order.merge_from(&other.col_order);
        let replica = self.row_order.replica_id;
        for (&key, other_cell) in &other.cells {
            self.cells
                .entry(key)
                .or_insert_with(|| CrdtText::new(replica))
                .merge_from(other_cell);
        }
    }
}

/// Top-level block stored in a [`CrdtDocument`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CrdtBlock {
    Paragraph(CrdtParagraph),
    Table(CrdtTable),
}

/// Collaborative multi-paragraph and table document bridging directly with [`Document`] and [`DocumentCore`].
///
/// All local allocations draw from a single document-wide monotonic clock per [`ReplicaId`],
/// so a single [`StateVector`] tracks causal progress accurately across blocks, paragraphs,
/// tables, rows, columns, cells, and format marks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrdtDocument {
    pub replica_id: ReplicaId,
    pub title: String,
    pub next_clock: u64,
    pub block_order: CrdtIdSeq,
    pub blocks: BTreeMap<ItemId, CrdtBlock>,
}

impl CrdtDocument {
    pub fn new(replica_id: ReplicaId) -> Self {
        Self {
            replica_id,
            title: String::new(),
            next_clock: 0,
            block_order: CrdtIdSeq::new(replica_id),
            blocks: BTreeMap::new(),
        }
    }

    fn alloc_clock(&mut self, len: u64) -> Clock {
        let sv_clock = self.state_vector().get(self.replica_id).0;
        if self.next_clock < sv_clock {
            self.next_clock = sv_clock;
        }
        let start = Clock(self.next_clock);
        self.next_clock = self.next_clock.saturating_add(len);
        start
    }

    /// Inserts a new paragraph block at visible block index `pos`, returning its stable [`ItemId`].
    pub fn insert_paragraph(&mut self, pos: usize, initial_text: &str) -> ItemId {
        let blk_clock = self.alloc_clock(1);
        let (id, _) = self.block_order.insert_at_with_clock(pos, blk_clock);
        let mut para = CrdtParagraph::new(id, self.replica_id);
        let text_len = initial_text.chars().count() as u64;
        if text_len > 0 {
            let txt_clock = self.alloc_clock(text_len);
            para.text.insert_with_clock(0, initial_text, txt_clock);
        }
        self.blocks.insert(id, CrdtBlock::Paragraph(para));
        id
    }

    /// Inserts `text` into paragraph `block_id` at visible character offset `pos` using the
    /// document-wide clock space.
    pub fn insert_text_in_paragraph(
        &mut self,
        block_id: ItemId,
        pos: usize,
        text: &str,
    ) -> Option<CrdtItem> {
        let char_len = text.chars().count() as u64;
        if char_len == 0 {
            return None;
        }
        if !matches!(self.blocks.get(&block_id), Some(CrdtBlock::Paragraph(_))) {
            return None;
        }
        let clk = self.alloc_clock(char_len);
        match self.blocks.get_mut(&block_id) {
            Some(CrdtBlock::Paragraph(p)) => p.text.insert_with_clock(pos, text, clk),
            _ => None,
        }
    }

    /// Deletes `count` characters from paragraph `block_id` at visible offset `pos`.
    pub fn delete_text_in_paragraph(
        &mut self,
        block_id: ItemId,
        pos: usize,
        count: usize,
    ) -> Vec<DeleteRange> {
        match self.blocks.get_mut(&block_id) {
            Some(CrdtBlock::Paragraph(p)) => p.text.delete(pos, count),
            _ => Vec::new(),
        }
    }

    /// Applies a [`FormatAttr`] over `[pos .. pos + count)` in paragraph `block_id` using the
    /// document-wide clock space.
    pub fn format_paragraph_range(
        &mut self,
        block_id: ItemId,
        pos: usize,
        count: usize,
        attr: FormatAttr,
    ) -> Vec<FormatOp> {
        let sv_clock = self.state_vector().get(self.replica_id).0;
        if self.next_clock < sv_clock {
            self.next_clock = sv_clock;
        }
        let mut next = self.next_clock;
        let ops = match self.blocks.get_mut(&block_id) {
            Some(CrdtBlock::Paragraph(p)) => {
                p.text.format_range_with_clock(pos, count, attr, &mut next)
            }
            _ => Vec::new(),
        };
        self.next_clock = next;
        ops
    }

    /// Inserts a new `rows × cols` table block at visible block index `pos`, returning its [`ItemId`].
    pub fn insert_table(&mut self, pos: usize, rows: usize, cols: usize) -> ItemId {
        let blk_clock = self.alloc_clock(1);
        let (id, _) = self.block_order.insert_at_with_clock(pos, blk_clock);
        let table_num = (self.blocks.len() as u32) + 1;
        let mut tbl = CrdtTable::new(id, table_num, self.replica_id);
        for c in 0..cols {
            let clk = self.alloc_clock(1);
            tbl.insert_col_with_clock(c, clk);
        }
        for r in 0..rows {
            let clk = self.alloc_clock(1);
            tbl.insert_row_with_clock(r, clk);
        }
        self.blocks.insert(id, CrdtBlock::Table(tbl));
        id
    }

    /// Inserts a row into table `table_id` at visible row position `row_pos`.
    pub fn insert_table_row(&mut self, table_id: ItemId, row_pos: usize) -> Option<ItemId> {
        if !matches!(self.blocks.get(&table_id), Some(CrdtBlock::Table(_))) {
            return None;
        }
        let clk = self.alloc_clock(1);
        match self.blocks.get_mut(&table_id) {
            Some(CrdtBlock::Table(t)) => Some(t.insert_row_with_clock(row_pos, clk)),
            _ => None,
        }
    }

    /// Inserts a column into table `table_id` at visible column position `col_pos`.
    pub fn insert_table_col(&mut self, table_id: ItemId, col_pos: usize) -> Option<ItemId> {
        if !matches!(self.blocks.get(&table_id), Some(CrdtBlock::Table(_))) {
            return None;
        }
        let clk = self.alloc_clock(1);
        match self.blocks.get_mut(&table_id) {
            Some(CrdtBlock::Table(t)) => Some(t.insert_col_with_clock(col_pos, clk)),
            _ => None,
        }
    }

    /// Inserts `text` into cell `(row_pos, col_pos)` of table `table_id` at visible offset `pos`.
    pub fn insert_cell_text(
        &mut self,
        table_id: ItemId,
        row_pos: usize,
        col_pos: usize,
        pos: usize,
        text: &str,
    ) -> Option<CrdtItem> {
        let char_len = text.chars().count() as u64;
        if char_len == 0 {
            return None;
        }
        let exists = match self.blocks.get(&table_id) {
            Some(CrdtBlock::Table(t)) => row_pos < t.row_count() && col_pos < t.col_count(),
            _ => false,
        };
        if !exists {
            return None;
        }
        let clk = self.alloc_clock(char_len);
        match self.blocks.get_mut(&table_id) {
            Some(CrdtBlock::Table(t)) => t
                .cell_text_mut(row_pos, col_pos)
                .and_then(|c| c.insert_with_clock(pos, text, clk)),
            _ => None,
        }
    }

    /// Deletes (tombstones) the visible block at `pos`.
    pub fn delete_block(&mut self, pos: usize) -> Option<DeleteRange> {
        self.block_order.delete_at(pos)
    }

    /// Returns visible block IDs in converged YATA order.
    pub fn visible_block_ids(&self) -> Vec<ItemId> {
        self.block_order.visible_ids()
    }

    /// Mutable access to a paragraph block by stable [`ItemId`].
    pub fn paragraph_mut(&mut self, id: ItemId) -> Option<&mut CrdtParagraph> {
        match self.blocks.get_mut(&id) {
            Some(CrdtBlock::Paragraph(p)) => Some(p),
            _ => None,
        }
    }

    /// Mutable access to a table block by stable [`ItemId`].
    pub fn table_mut(&mut self, id: ItemId) -> Option<&mut CrdtTable> {
        match self.blocks.get_mut(&id) {
            Some(CrdtBlock::Table(t)) => Some(t),
            _ => None,
        }
    }

    /// Computes an aggregate [`StateVector`] across `block_order` and all paragraph/table CRDTs.
    pub fn state_vector(&self) -> StateVector {
        let mut sv = self.block_order.inner().state_vector();
        for block in self.blocks.values() {
            match block {
                CrdtBlock::Paragraph(p) => sv.merge(&p.text.state_vector()),
                CrdtBlock::Table(t) => {
                    sv.merge(&t.row_order.inner().state_vector());
                    sv.merge(&t.col_order.inner().state_vector());
                    for cell in t.cells.values() {
                        sv.merge(&cell.state_vector());
                    }
                }
            }
        }
        sv
    }

    /// Merges all blocks, paragraphs, tables, and rich-text formatting from `other` into `self`.
    pub fn merge_from(&mut self, other: &CrdtDocument) {
        if self.title.is_empty() && !other.title.is_empty() {
            self.title = other.title.clone();
        }
        self.block_order.merge_from(&other.block_order);
        let replica = self.replica_id;
        for (&id, other_block) in &other.blocks {
            match other_block {
                CrdtBlock::Paragraph(op) => {
                    let entry = self
                        .blocks
                        .entry(id)
                        .or_insert_with(|| CrdtBlock::Paragraph(CrdtParagraph::new(id, replica)));
                    if let CrdtBlock::Paragraph(p) = entry {
                        p.text.merge_from(&op.text);
                        if p.para_shape_id == 0 {
                            p.para_shape_id = op.para_shape_id;
                        }
                        if p.style_id == 0 {
                            p.style_id = op.style_id;
                        }
                    }
                }
                CrdtBlock::Table(ot) => {
                    let entry = self.blocks.entry(id).or_insert_with(|| {
                        CrdtBlock::Table(CrdtTable::new(id, ot.table_num, replica))
                    });
                    if let CrdtBlock::Table(t) = entry {
                        t.merge_from(ot);
                    }
                }
            }
        }
        let sv_clock = self.state_vector().get(self.replica_id).0;
        if self.next_clock < sv_clock {
            self.next_clock = sv_clock;
        }
    }

    /// Returns a cloned copy of this document initialized with a different local `replica_id`
    /// (useful for forking a synced peer replica).
    pub fn fork_as_replica(&self, new_replica: ReplicaId) -> Self {
        let mut cloned = self.clone();
        cloned.rebind_replica(new_replica);
        cloned
    }

    /// Rebinds the local `replica_id` of this document and all contained CRDT sequences.
    pub fn rebind_replica(&mut self, new_replica: ReplicaId) {
        self.replica_id = new_replica;
        self.block_order.replica_id = new_replica;
        self.block_order.inner.replica_id = new_replica;
        for block in self.blocks.values_mut() {
            match block {
                CrdtBlock::Paragraph(p) => p.text.replica_id = new_replica,
                CrdtBlock::Table(t) => {
                    t.row_order.replica_id = new_replica;
                    t.row_order.inner.replica_id = new_replica;
                    t.col_order.replica_id = new_replica;
                    t.col_order.inner.replica_id = new_replica;
                    for cell in t.cells.values_mut() {
                        cell.replica_id = new_replica;
                    }
                }
            }
        }
        self.next_clock = self.state_vector().get(new_replica).0;
    }

    /// Bridges an existing [`Document`] into a [`CrdtDocument`].
    pub fn from_document(doc: &Document, replica_id: ReplicaId) -> Self {
        let mut crdt = Self::new(replica_id);
        crdt.title = doc.summary.title.clone();

        for section in &doc.sections {
            for para in &section.paragraphs {
                let first_table = para.tables().next();
                if let Some(tbl) = first_table {
                    let pos = crdt.visible_block_ids().len();
                    let row_count = tbl.rows.len();
                    let col_count = tbl
                        .rows
                        .iter()
                        .map(|r| r.cells.len())
                        .max()
                        .unwrap_or(tbl.col_count as usize);
                    let bid = crdt.insert_table(pos, row_count, col_count);
                    if let Some(ct) = crdt.table_mut(bid) {
                        ct.table_num = tbl.id;
                    }
                    for (r_idx, row) in tbl.rows.iter().enumerate() {
                        for (c_idx, cell) in row.cells.iter().enumerate() {
                            let txt = cell.plain_text();
                            if !txt.is_empty() {
                                crdt.insert_cell_text(bid, r_idx, c_idx, 0, &txt);
                            }
                        }
                    }
                    continue;
                }

                let pos = crdt.visible_block_ids().len();
                let bid = crdt.insert_paragraph(pos, "");
                if let Some(cp) = crdt.paragraph_mut(bid) {
                    cp.para_shape_id = para.para_shape_id;
                    cp.style_id = para.style_id;
                }
                let mut char_cursor = 0usize;
                for run in &para.runs {
                    let text = if !run.text.is_empty() {
                        run.text.clone()
                    } else if let Some(ctrl) = &run.control {
                        match ctrl {
                            InlineControl::Tab => "\t".to_string(),
                            InlineControl::LineBreak => "\n".to_string(),
                            InlineControl::Field(f) => f.text.clone(),
                            _ => String::new(),
                        }
                    } else {
                        String::new()
                    };
                    let char_len = text.chars().count();
                    if char_len == 0 {
                        continue;
                    }
                    crdt.insert_text_in_paragraph(bid, char_cursor, &text);
                    if let Some(cs) = doc
                        .doc_info
                        .char_shapes
                        .iter()
                        .find(|c| c.id == run.char_shape_id)
                    {
                        apply_char_shape_marks_doc(&mut crdt, bid, char_cursor, char_len, cs);
                    }
                    char_cursor += char_len;
                }
            }
        }
        crdt
    }

    /// Bridges a [`DocumentCore`] into a [`CrdtDocument`].
    pub fn from_document_core(core: &DocumentCore, replica_id: ReplicaId) -> Self {
        Self::from_document(core.document(), replica_id)
    }

    /// Materializes this [`CrdtDocument`] back into a [`Document`].
    pub fn to_document(&self) -> Document {
        let mut doc = Document::new_blank();
        doc.summary.title = self.title.clone();
        doc.sections[0].paragraphs.clear();
        let content_width = doc.sections[0].page_def.content_width();

        let mut next_table_id = 1u32;
        for bid in self.visible_block_ids() {
            let Some(block) = self.blocks.get(&bid) else {
                continue;
            };
            match block {
                CrdtBlock::Paragraph(cp) => {
                    let spans = cp.text.to_formatted_spans();
                    let mut runs = Vec::with_capacity(spans.len());
                    for span in spans {
                        let cs_id = intern_resolved_format(&mut doc, &span.format);
                        runs.push(Run::text(cs_id, span.text));
                    }
                    doc.sections[0].paragraphs.push(Paragraph {
                        para_shape_id: cp.para_shape_id,
                        style_id: cp.style_id,
                        runs,
                        ..Paragraph::default()
                    });
                }
                CrdtBlock::Table(ct) => {
                    let row_ids = ct.row_order.visible_ids();
                    let col_ids = ct.col_order.visible_ids();
                    let rows = row_ids.len().max(1) as u16;
                    let cols = col_ids.len().max(1) as u16;
                    let tid = if ct.table_num > 0 {
                        ct.table_num
                    } else {
                        let v = next_table_id;
                        next_table_id += 1;
                        v
                    };
                    let mut table = Table::new_grid(tid, rows, cols, content_width);
                    for (r_idx, &rid) in row_ids.iter().enumerate() {
                        for (c_idx, &cid) in col_ids.iter().enumerate() {
                            if let Some(cell) = table.cell_mut(r_idx, c_idx) {
                                let cell_para = match ct.cells.get(&(rid, cid)) {
                                    Some(cell_crdt) => {
                                        let spans = cell_crdt.to_formatted_spans();
                                        if spans.is_empty() {
                                            Paragraph::default()
                                        } else {
                                            let runs = spans
                                                .into_iter()
                                                .map(|s| {
                                                    let cs_id =
                                                        intern_resolved_format(&mut doc, &s.format);
                                                    Run::text(cs_id, s.text)
                                                })
                                                .collect();
                                            Paragraph {
                                                runs,
                                                ..Paragraph::default()
                                            }
                                        }
                                    }
                                    None => Paragraph::default(),
                                };
                                cell.paragraphs = vec![cell_para];
                            }
                        }
                    }
                    doc.sections[0]
                        .paragraphs
                        .push(Paragraph::with_table(table));
                }
            }
        }

        if doc.sections[0].paragraphs.is_empty() {
            doc.sections[0].paragraphs.push(Paragraph::default());
        }
        if doc.sections.is_empty() {
            doc.sections.push(Section::new(0));
        }
        doc
    }

    /// Materializes this [`CrdtDocument`] directly into a [`DocumentCore`].
    pub fn to_document_core(&self) -> DocumentCore {
        DocumentCore::new(self.to_document())
    }
}

fn apply_char_shape_marks_doc(
    crdt: &mut CrdtDocument,
    block_id: ItemId,
    start: usize,
    len: usize,
    cs: &CharShape,
) {
    if cs.bold {
        crdt.format_paragraph_range(block_id, start, len, FormatAttr::Bold(true));
    }
    if cs.italic {
        crdt.format_paragraph_range(block_id, start, len, FormatAttr::Italic(true));
    }
    if cs.underline != UnderlineKind::None {
        crdt.format_paragraph_range(block_id, start, len, FormatAttr::Underline(true));
    }
    if cs.strikeout {
        crdt.format_paragraph_range(block_id, start, len, FormatAttr::Strikeout(true));
    }
    let rgb = color_ref_to_rgb24(cs.text_color);
    if rgb != 0 {
        crdt.format_paragraph_range(block_id, start, len, FormatAttr::TextColor(rgb));
    }
    let pt10 = (cs.base_size.to_pt() * 10.0).round().clamp(10.0, 2000.0) as u16;
    if pt10 != 100 {
        crdt.format_paragraph_range(block_id, start, len, FormatAttr::FontSizePt10(pt10));
    }
}

fn intern_resolved_format(doc: &mut Document, fmt: &ResolvedFormat) -> u16 {
    if fmt.is_default() {
        return 0;
    }
    let target_size = HwpUnit::from_pt(f64::from(fmt.font_size_pt10) / 10.0);
    let target_color = rgb24_to_color_ref(fmt.text_color);
    let target_underline = if fmt.underline {
        UnderlineKind::Bottom
    } else {
        UnderlineKind::None
    };

    if let Some(existing) = doc.doc_info.char_shapes.iter().find(|cs| {
        cs.bold == fmt.bold
            && cs.italic == fmt.italic
            && cs.underline == target_underline
            && cs.strikeout == fmt.strikeout
            && cs.text_color == target_color
            && cs.base_size == target_size
    }) {
        return existing.id;
    }

    let cs = CharShape {
        base_size: target_size,
        bold: fmt.bold,
        italic: fmt.italic,
        underline: target_underline,
        strikeout: fmt.strikeout,
        text_color: target_color,
        ..CharShape::default()
    };
    doc.doc_info.push_char_shape(cs)
}

#[inline]
fn color_ref_to_rgb24(c: ColorRef) -> u32 {
    ((c.r as u32) << 16) | ((c.g as u32) << 8) | (c.b as u32)
}

#[inline]
fn rgb24_to_color_ref(rgb: u32) -> ColorRef {
    ColorRef::rgb(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

/// Converts a character offset in `s` into its UTF-8 byte index.
pub(crate) fn char_to_byte_index(s: &str, char_offset: usize) -> usize {
    s.char_indices()
        .nth(char_offset)
        .map_or(s.len(), |(byte_idx, _)| byte_idx)
}
