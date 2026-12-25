//! Multi-User Awareness & Presence (`presence`).
//!
//! 100% deterministic and WASM-safe (zero `SystemTime::now()` / `Instant::now()`):
//! tracks peer cursors, multi-range selections, active IME composing indicators
//! (critical for Korean Hangul / CJK composition), author name/color, logical-tick
//! expiry, and compact LWW delta broadcasts.

use crate::document_core::collab::crdt::ReplicaId;
use crate::error::{Hwp2xError, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Logical document cursor coordinate within a section/paragraph.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct CursorAnchor {
    pub section: usize,
    pub paragraph: usize,
    pub char_offset: usize,
}

impl CursorAnchor {
    #[inline]
    pub const fn new(section: usize, paragraph: usize, char_offset: usize) -> Self {
        Self {
            section,
            paragraph,
            char_offset,
        }
    }
}

/// Directed selection range (supports multi-cursor / multi-range selections).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct SelectionRange {
    pub anchor: CursorAnchor,
    pub focus: CursorAnchor,
}

impl SelectionRange {
    #[inline]
    pub const fn new(anchor: CursorAnchor, focus: CursorAnchor) -> Self {
        Self { anchor, focus }
    }

    #[inline]
    pub const fn collapsed(pos: CursorAnchor) -> Self {
        Self {
            anchor: pos,
            focus: pos,
        }
    }

    #[inline]
    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.focus
    }

    /// Returns `(start, end)` ordered with `start <= end`.
    #[inline]
    pub fn normalized(&self) -> (CursorAnchor, CursorAnchor) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

/// Active IME (Input Method Editor) composition state for Hangul/CJK preedit display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeComposingState {
    pub active: bool,
    pub preedit_text: String,
    pub anchor: CursorAnchor,
    pub cursor_in_preedit: usize,
}

impl ImeComposingState {
    pub fn active_at(anchor: CursorAnchor, preedit_text: impl Into<String>) -> Self {
        let preedit_text = preedit_text.into();
        let cursor_in_preedit = preedit_text.chars().count();
        Self {
            active: true,
            preedit_text,
            anchor,
            cursor_in_preedit,
        }
    }
}

/// Complete live presence state for a single collaborative peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPresence {
    pub replica_id: ReplicaId,
    pub author_name: String,
    /// CSS hex color string (e.g. `"#2563EB"`).
    pub color: String,
    pub cursor: Option<CursorAnchor>,
    pub selections: Vec<SelectionRange>,
    pub ime_composing: Option<ImeComposingState>,
    /// Per-peer monotonic state version used for LWW merge ordering.
    pub logical_clock: u64,
    /// Logical tick at which this peer state was last observed locally.
    pub last_seen_tick: u64,
}

impl PeerPresence {
    pub fn new(
        replica_id: ReplicaId,
        author_name: impl Into<String>,
        color: impl Into<String>,
    ) -> Self {
        Self {
            replica_id,
            author_name: author_name.into(),
            color: color.into(),
            cursor: None,
            selections: Vec::new(),
            ime_composing: None,
            logical_clock: 1,
            last_seen_tick: 0,
        }
    }

    pub fn is_composing(&self) -> bool {
        self.ime_composing.as_ref().is_some_and(|ime| ime.active)
    }
}

/// Incremental awareness delta broadcast between peers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwarenessDelta {
    pub updates: Vec<PeerPresence>,
    pub removed: Vec<ReplicaId>,
}

impl AwarenessDelta {
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.removed.is_empty()
    }

    /// Encodes this awareness delta to canonical JSON bytes for transport.
    pub fn encode_bytes(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self).map_err(Hwp2xError::Json)
    }

    /// Decodes an awareness delta from transport bytes.
    pub fn decode_bytes(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).map_err(Hwp2xError::Json)
    }
}

/// Default logical-tick TTL before an inactive remote peer expires.
pub const DEFAULT_AWARENESS_EXPIRY_TICKS: u64 = 30;

/// Deterministic multi-user awareness registry with logical-tick expiry and delta broadcasts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwarenessState {
    pub local_replica: ReplicaId,
    pub current_tick: u64,
    pub expiry_ticks: u64,
    peers: BTreeMap<ReplicaId, PeerPresence>,
    dirty_peers: BTreeSet<ReplicaId>,
    pending_removals: BTreeSet<ReplicaId>,
}

impl AwarenessState {
    pub fn new(local_replica: ReplicaId, expiry_ticks: u64) -> Self {
        Self {
            local_replica,
            current_tick: 0,
            expiry_ticks: expiry_ticks.max(1),
            peers: BTreeMap::new(),
            dirty_peers: BTreeSet::new(),
            pending_removals: BTreeSet::new(),
        }
    }

    /// Initializes or updates the local peer's author display name and color.
    pub fn set_local_author(&mut self, author_name: impl Into<String>, color: impl Into<String>) {
        let tick = self.current_tick;
        let replica = self.local_replica;
        let entry = self
            .peers
            .entry(replica)
            .or_insert_with(|| PeerPresence::new(replica, "", ""));
        entry.author_name = author_name.into();
        entry.color = color.into();
        entry.logical_clock = entry.logical_clock.saturating_add(1);
        entry.last_seen_tick = tick;
        self.pending_removals.remove(&replica);
        self.dirty_peers.insert(replica);
    }

    /// Updates the local peer's primary cursor position.
    pub fn set_local_cursor(&mut self, cursor: Option<CursorAnchor>) {
        let tick = self.current_tick;
        let replica = self.local_replica;
        let entry = self
            .peers
            .entry(replica)
            .or_insert_with(|| PeerPresence::new(replica, "Anonymous", "#2563EB"));
        entry.cursor = cursor;
        entry.logical_clock = entry.logical_clock.saturating_add(1);
        entry.last_seen_tick = tick;
        self.pending_removals.remove(&replica);
        self.dirty_peers.insert(replica);
    }

    /// Updates the local peer's multi-range selections (and syncs primary cursor to last focus).
    pub fn set_local_selections(&mut self, selections: Vec<SelectionRange>) {
        let tick = self.current_tick;
        let replica = self.local_replica;
        let entry = self
            .peers
            .entry(replica)
            .or_insert_with(|| PeerPresence::new(replica, "Anonymous", "#2563EB"));
        entry.cursor = selections.last().map(|s| s.focus);
        entry.selections = selections;
        entry.logical_clock = entry.logical_clock.saturating_add(1);
        entry.last_seen_tick = tick;
        self.pending_removals.remove(&replica);
        self.dirty_peers.insert(replica);
    }

    /// Sets or clears the local peer's active IME composing indicator.
    pub fn set_local_ime(&mut self, ime: Option<ImeComposingState>) {
        let tick = self.current_tick;
        let replica = self.local_replica;
        let entry = self
            .peers
            .entry(replica)
            .or_insert_with(|| PeerPresence::new(replica, "Anonymous", "#2563EB"));
        entry.ime_composing = ime;
        entry.logical_clock = entry.logical_clock.saturating_add(1);
        entry.last_seen_tick = tick;
        self.pending_removals.remove(&replica);
        self.dirty_peers.insert(replica);
    }

    /// Upserts a peer's presence using LWW on `logical_clock`.
    /// Returns `true` if the peer state was accepted (newer or equal refresh).
    pub fn upsert_peer(&mut self, mut presence: PeerPresence) -> bool {
        let replica = presence.replica_id;
        if let Some(existing) = self.peers.get(&replica)
            && presence.logical_clock < existing.logical_clock
        {
            return false;
        }
        presence.last_seen_tick = self.current_tick;
        self.peers.insert(replica, presence);
        self.pending_removals.remove(&replica);
        self.dirty_peers.insert(replica);
        true
    }

    /// Explicitly removes a peer (e.g., on disconnect) and marks it for removal broadcast.
    pub fn remove_peer(&mut self, replica: ReplicaId) -> bool {
        if self.peers.remove(&replica).is_some() {
            self.dirty_peers.remove(&replica);
            self.pending_removals.insert(replica);
            true
        } else {
            false
        }
    }

    /// Advances the logical clock by `delta_ticks`, expiring any remote peers whose inactivity
    /// reached `expiry_ticks`. Returns the sorted list of expired [`ReplicaId`]s.
    pub fn advance_tick(&mut self, delta_ticks: u64) -> Vec<ReplicaId> {
        self.current_tick = self.current_tick.saturating_add(delta_ticks);
        let now = self.current_tick;
        let ttl = self.expiry_ticks;
        let local = self.local_replica;

        // Refresh local peer heartbeat automatically.
        if let Some(local_peer) = self.peers.get_mut(&local) {
            local_peer.last_seen_tick = now;
        }

        let expired: Vec<ReplicaId> = self
            .peers
            .iter()
            .filter(|&(&rep, peer)| rep != local && now.saturating_sub(peer.last_seen_tick) >= ttl)
            .map(|(&rep, _)| rep)
            .collect();

        for &rep in &expired {
            self.peers.remove(&rep);
            self.dirty_peers.remove(&rep);
            self.pending_removals.insert(rep);
        }
        expired
    }

    /// Drains all dirty updates and removals since the last call into an [`AwarenessDelta`]
    /// suitable for network broadcast.
    pub fn take_delta(&mut self) -> AwarenessDelta {
        let dirty = std::mem::take(&mut self.dirty_peers);
        let removed: Vec<ReplicaId> = std::mem::take(&mut self.pending_removals)
            .into_iter()
            .collect();
        let updates: Vec<PeerPresence> = dirty
            .into_iter()
            .filter_map(|rep| self.peers.get(&rep).cloned())
            .collect();
        AwarenessDelta { updates, removed }
    }

    /// Produces a full-state snapshot delta containing all active peers (for newly joined peers).
    pub fn full_snapshot_delta(&self) -> AwarenessDelta {
        AwarenessDelta {
            updates: self.peers.values().cloned().collect(),
            removed: Vec::new(),
        }
    }

    /// Applies an incoming [`AwarenessDelta`] from a remote peer using LWW resolution.
    /// Returns the number of peers added, updated, or removed.
    pub fn apply_delta(&mut self, delta: &AwarenessDelta) -> usize {
        let mut changed = 0usize;
        for incoming in &delta.updates {
            if incoming.replica_id == self.local_replica {
                continue;
            }
            let accept = match self.peers.get(&incoming.replica_id) {
                None => true,
                Some(existing) => incoming.logical_clock >= existing.logical_clock,
            };
            if accept {
                let mut cloned = incoming.clone();
                cloned.last_seen_tick = self.current_tick;
                self.peers.insert(cloned.replica_id, cloned);
                changed += 1;
            }
        }
        for &rep in &delta.removed {
            if rep != self.local_replica && self.peers.remove(&rep).is_some() {
                changed += 1;
            }
        }
        changed
    }

    /// Returns a specific peer's current presence, if active.
    pub fn peer(&self, replica_id: ReplicaId) -> Option<&PeerPresence> {
        self.peers.get(&replica_id)
    }

    /// Returns all currently active peers in deterministic [`ReplicaId`] order.
    pub fn active_peers(&self) -> Vec<&PeerPresence> {
        self.peers.values().collect()
    }

    /// Returns all peers currently displaying an active IME composition preedit.
    pub fn composing_peers(&self) -> Vec<&PeerPresence> {
        self.peers.values().filter(|p| p.is_composing()).collect()
    }

    pub fn active_count(&self) -> usize {
        self.peers.len()
    }
}
