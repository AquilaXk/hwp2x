//! Tamper-Evident SHA-256 Hash-Chained Revision Log (`audit_log`).
//!
//! Stores immutable, content-addressed [`RevisionSnapshot`] entries chained via
//! pure-Rust FIPS 180-4 SHA-256 (`crate::model::preservation::sha256_digest`),
//! with branch & immutable tag pointers, full chain verification ([`RevisionLog::verify_chain`]),
//! and deterministic revision checkout ([`RevisionLog::checkout_revision`]).
//!
//! Zero `SystemTime::now()` / `Instant::now()` — 100% WASM-safe and deterministic.

use crate::document_core::collab::crdt::{CrdtDocument, CrdtText, ReplicaId};
use crate::document_core::collab::sync::{apply_text_update, apply_update};
use crate::error::{Hwp2xError, Result};
use crate::model::preservation::sha256_digest;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// 32-byte SHA-256 content-addressed revision identifier.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RevisionHash(pub [u8; 32]);

impl RevisionHash {
    pub const ZERO: Self = Self([0u8; 32]);

    /// Renders this SHA-256 digest as a 64-character lowercase hexadecimal string.
    pub fn to_hex(&self) -> String {
        let mut out = String::with_capacity(64);
        for b in self.0 {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }

    /// Parses a 64-character hexadecimal string into a [`RevisionHash`].
    pub fn from_hex(hex: &str) -> Result<Self> {
        if hex.len() != 64 {
            return Err(Hwp2xError::InvalidFormat(format!(
                "audit_log: expected 64 hex chars for SHA-256 hash, got {}",
                hex.len()
            )));
        }
        let mut bytes = [0u8; 32];
        let (chunks, _) = hex.as_bytes().as_chunks::<2>();
        for (slot, &[hi_b, lo_b]) in bytes.iter_mut().zip(chunks.iter()) {
            let hi = hex_nibble(hi_b)?;
            let lo = hex_nibble(lo_b)?;
            *slot = (hi << 4) | lo;
        }
        Ok(Self(bytes))
    }
}

impl fmt::Debug for RevisionHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RevisionHash({})", &self.to_hex()[..12])
    }
}

impl fmt::Display for RevisionHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

fn hex_nibble(b: u8) -> Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        other => Err(Hwp2xError::InvalidFormat(format!(
            "audit_log: invalid hex byte 0x{other:02x}"
        ))),
    }
}

/// Immutable SHA-256 hash-chained revision snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionSnapshot {
    pub hash: RevisionHash,
    pub parent_hash: Option<RevisionHash>,
    pub author: String,
    pub logical_ts: u64,
    pub summary: String,
    /// Compact binary `HWUP` CRDT delta from [`crate::document_core::collab::sync`].
    pub delta: Vec<u8>,
}

impl RevisionSnapshot {
    /// Constructs a new snapshot and seals it with its canonical SHA-256 hash.
    pub fn new(
        parent_hash: Option<RevisionHash>,
        author: impl Into<String>,
        logical_ts: u64,
        summary: impl Into<String>,
        delta: Vec<u8>,
    ) -> Self {
        let mut snap = Self {
            hash: RevisionHash::ZERO,
            parent_hash,
            author: author.into(),
            logical_ts,
            summary: summary.into(),
            delta,
        };
        snap.hash = snap.compute_hash();
        snap
    }

    /// Recomputes the canonical length-prefixed SHA-256 digest over all snapshot fields.
    pub fn compute_hash(&self) -> RevisionHash {
        let mut buf = Vec::with_capacity(
            6 + 33 + 8 + self.author.len() + 8 + 8 + self.summary.len() + 8 + self.delta.len(),
        );
        // Domain separation prefix + version
        buf.extend_from_slice(b"HWREV\x01");
        match self.parent_hash {
            Some(p) => {
                buf.push(1);
                buf.extend_from_slice(&p.0);
            }
            None => buf.push(0),
        }
        buf.extend_from_slice(&(self.author.len() as u64).to_le_bytes());
        buf.extend_from_slice(self.author.as_bytes());
        buf.extend_from_slice(&self.logical_ts.to_le_bytes());
        buf.extend_from_slice(&(self.summary.len() as u64).to_le_bytes());
        buf.extend_from_slice(self.summary.as_bytes());
        buf.extend_from_slice(&(self.delta.len() as u64).to_le_bytes());
        buf.extend_from_slice(&self.delta);
        RevisionHash(sha256_digest(&buf))
    }

    /// Returns `true` if `self.hash` matches the recomputed SHA-256 digest.
    pub fn verify_hash(&self) -> bool {
        self.hash == self.compute_hash()
    }
}

/// Structured integrity violation reported by [`RevisionLog::verify_chain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainVerificationError {
    KeyMismatch {
        key: RevisionHash,
        snapshot_hash: RevisionHash,
    },
    HashMismatch {
        revision: RevisionHash,
        expected: RevisionHash,
        actual: RevisionHash,
    },
    MissingParent {
        revision: RevisionHash,
        parent: RevisionHash,
    },
    CycleDetected {
        revision: RevisionHash,
    },
    DanglingBranch {
        branch: String,
        target: RevisionHash,
    },
    DanglingTag {
        tag: String,
        target: RevisionHash,
    },
}

impl fmt::Display for ChainVerificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyMismatch { key, snapshot_hash } => {
                write!(
                    f,
                    "revision map key {key} mismatches snapshot hash {snapshot_hash}"
                )
            }
            Self::HashMismatch {
                revision,
                expected,
                actual,
            } => write!(
                f,
                "tampered revision {revision}: expected SHA-256 {expected}, computed {actual}"
            ),
            Self::MissingParent { revision, parent } => {
                write!(f, "revision {revision} references missing parent {parent}")
            }
            Self::CycleDetected { revision } => {
                write!(f, "cycle detected in revision ancestry at {revision}")
            }
            Self::DanglingBranch { branch, target } => {
                write!(f, "branch '{branch}' points to missing revision {target}")
            }
            Self::DanglingTag { tag, target } => {
                write!(f, "tag '{tag}' points to missing revision {target}")
            }
        }
    }
}

impl std::error::Error for ChainVerificationError {}

/// Tamper-evident SHA-256 hash-chained revision history with branch & tag pointers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionLog {
    pub revisions: BTreeMap<RevisionHash, RevisionSnapshot>,
    order: Vec<RevisionHash>,
    branches: BTreeMap<String, RevisionHash>,
    tags: BTreeMap<String, RevisionHash>,
    head_branch: String,
}

impl Default for RevisionLog {
    fn default() -> Self {
        Self::new()
    }
}

impl RevisionLog {
    /// Creates an empty revision log positioned on branch `"main"`.
    pub fn new() -> Self {
        Self {
            revisions: BTreeMap::new(),
            order: Vec::new(),
            branches: BTreeMap::new(),
            tags: BTreeMap::new(),
            head_branch: "main".to_string(),
        }
    }

    /// Returns the name of the active head branch.
    pub fn head_branch(&self) -> &str {
        &self.head_branch
    }

    /// Returns the [`RevisionHash`] currently pointed to by `head_branch`, if any.
    pub fn head(&self) -> Option<RevisionHash> {
        self.branches.get(&self.head_branch).copied()
    }

    /// Returns the total number of stored revisions.
    pub fn len(&self) -> usize {
        self.revisions.len()
    }

    pub fn is_empty(&self) -> bool {
        self.revisions.is_empty()
    }

    /// Commits a new revision on top of the current `head()`, advancing `head_branch`.
    pub fn commit(
        &mut self,
        author: impl Into<String>,
        logical_ts: u64,
        summary: impl Into<String>,
        delta: Vec<u8>,
    ) -> RevisionHash {
        let parent = self.head();
        let snap = RevisionSnapshot::new(parent, author, logical_ts, summary, delta);
        let hash = snap.hash;
        if let std::collections::btree_map::Entry::Vacant(e) = self.revisions.entry(hash) {
            e.insert(snap);
            self.order.push(hash);
        }
        self.branches.insert(self.head_branch.clone(), hash);
        hash
    }

    /// Commits a new revision with an explicit `parent` hash (for branching or DAG commits),
    /// optionally updating `branch` if `Some`.
    pub fn commit_on_parent(
        &mut self,
        parent: Option<RevisionHash>,
        branch: Option<&str>,
        author: impl Into<String>,
        logical_ts: u64,
        summary: impl Into<String>,
        delta: Vec<u8>,
    ) -> Result<RevisionHash> {
        if let Some(p) = parent
            && !self.revisions.contains_key(&p)
        {
            return Err(Hwp2xError::InvalidIndex(format!(
                "audit_log: parent revision {p} does not exist"
            )));
        }
        let snap = RevisionSnapshot::new(parent, author, logical_ts, summary, delta);
        let hash = snap.hash;
        if let std::collections::btree_map::Entry::Vacant(e) = self.revisions.entry(hash) {
            e.insert(snap);
            self.order.push(hash);
        }
        if let Some(bname) = branch {
            self.branches.insert(bname.to_string(), hash);
        }
        Ok(hash)
    }

    /// Creates or moves a named branch pointer to `target`.
    pub fn create_branch(&mut self, name: impl Into<String>, target: RevisionHash) -> Result<()> {
        if !self.revisions.contains_key(&target) {
            return Err(Hwp2xError::InvalidIndex(format!(
                "audit_log: branch target revision {target} does not exist"
            )));
        }
        self.branches.insert(name.into(), target);
        Ok(())
    }

    /// Switches `head_branch` to an existing branch and returns its tip [`RevisionHash`].
    pub fn switch_branch(&mut self, name: &str) -> Result<RevisionHash> {
        let tip = *self.branches.get(name).ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!("audit_log: branch '{name}' does not exist"))
        })?;
        self.head_branch = name.to_string();
        Ok(tip)
    }

    /// Creates an immutable named tag pointing to `target` (fails if tag already exists).
    pub fn create_tag(&mut self, name: impl Into<String>, target: RevisionHash) -> Result<()> {
        let name = name.into();
        if self.tags.contains_key(&name) {
            return Err(Hwp2xError::Command(format!(
                "audit_log: immutable tag '{name}' already exists"
            )));
        }
        if !self.revisions.contains_key(&target) {
            return Err(Hwp2xError::InvalidIndex(format!(
                "audit_log: tag target revision {target} does not exist"
            )));
        }
        self.tags.insert(name, target);
        Ok(())
    }

    pub fn branch(&self, name: &str) -> Option<RevisionHash> {
        self.branches.get(name).copied()
    }

    pub fn tag(&self, name: &str) -> Option<RevisionHash> {
        self.tags.get(name).copied()
    }

    pub fn branches(&self) -> &BTreeMap<String, RevisionHash> {
        &self.branches
    }

    pub fn tags(&self) -> &BTreeMap<String, RevisionHash> {
        &self.tags
    }

    pub fn get(&self, hash: &RevisionHash) -> Option<&RevisionSnapshot> {
        self.revisions.get(hash)
    }

    /// Resolves a branch name, tag name, or 64-char SHA-256 hex string to a [`RevisionHash`].
    pub fn resolve_ref(&self, reference: &str) -> Option<RevisionHash> {
        if let Some(&h) = self.branches.get(reference) {
            return Some(h);
        }
        if let Some(&h) = self.tags.get(reference) {
            return Some(h);
        }
        if let Ok(h) = RevisionHash::from_hex(reference)
            && self.revisions.contains_key(&h)
        {
            return Some(h);
        }
        None
    }

    /// Verifies cryptographic SHA-256 integrity, parent linkage, acyclicity, and branch/tag
    /// validity across the entire revision log.
    pub fn verify_chain(&self) -> std::result::Result<(), ChainVerificationError> {
        for (&key, snap) in &self.revisions {
            if key != snap.hash {
                return Err(ChainVerificationError::KeyMismatch {
                    key,
                    snapshot_hash: snap.hash,
                });
            }
            let actual = snap.compute_hash();
            if actual != snap.hash {
                return Err(ChainVerificationError::HashMismatch {
                    revision: snap.hash,
                    expected: snap.hash,
                    actual,
                });
            }
            if let Some(parent) = snap.parent_hash
                && !self.revisions.contains_key(&parent)
            {
                return Err(ChainVerificationError::MissingParent {
                    revision: snap.hash,
                    parent,
                });
            }
        }

        // Cycle check from every revision.
        for &start in self.revisions.keys() {
            let mut visited = BTreeSet::new();
            let mut cur = Some(start);
            while let Some(h) = cur {
                if !visited.insert(h) {
                    return Err(ChainVerificationError::CycleDetected { revision: h });
                }
                cur = self.revisions.get(&h).and_then(|s| s.parent_hash);
            }
        }

        for (branch, &target) in &self.branches {
            if !self.revisions.contains_key(&target) {
                return Err(ChainVerificationError::DanglingBranch {
                    branch: branch.clone(),
                    target,
                });
            }
        }

        for (tag, &target) in &self.tags {
            if !self.revisions.contains_key(&target) {
                return Err(ChainVerificationError::DanglingTag {
                    tag: tag.clone(),
                    target,
                });
            }
        }

        Ok(())
    }

    /// Returns the verified ancestry chain from genesis root to `target` (inclusive).
    pub fn ancestry_chain(&self, target: &RevisionHash) -> Result<Vec<&RevisionSnapshot>> {
        let mut chain = Vec::new();
        let mut visited = BTreeSet::new();
        let mut cur = Some(*target);
        while let Some(h) = cur {
            if !visited.insert(h) {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "audit_log: cycle detected while walking ancestry at {h}"
                )));
            }
            let snap = self.revisions.get(&h).ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("audit_log: revision {h} not found"))
            })?;
            let actual = snap.compute_hash();
            if actual != snap.hash || snap.hash != h {
                return Err(Hwp2xError::InvalidFormat(format!(
                    "audit_log: tampered revision {h} (computed {actual})"
                )));
            }
            chain.push(snap);
            cur = snap.parent_hash;
        }
        chain.reverse();
        Ok(chain)
    }

    /// Verifies the full SHA-256 ancestry chain to `hash` and replays every binary CRDT
    /// delta in order to reconstruct the exact [`CrdtDocument`] at that revision.
    pub fn checkout_revision(
        &self,
        hash: &RevisionHash,
        replica_id: ReplicaId,
    ) -> Result<CrdtDocument> {
        let chain = self.ancestry_chain(hash)?;
        let mut doc = CrdtDocument::new(replica_id);
        for snap in chain {
            if !snap.delta.is_empty() {
                apply_update(&mut doc, &snap.delta)?;
            }
        }
        Ok(doc)
    }

    /// Verifies ancestry to `hash` and replays text-level binary CRDT deltas into a [`CrdtText`].
    pub fn checkout_text_revision(
        &self,
        hash: &RevisionHash,
        replica_id: ReplicaId,
    ) -> Result<CrdtText> {
        let chain = self.ancestry_chain(hash)?;
        let mut text = CrdtText::new(replica_id);
        for snap in chain {
            if !snap.delta.is_empty() {
                apply_text_update(&mut text, &snap.delta)?;
            }
        }
        Ok(text)
    }

    /// Resolves `reference` (branch, tag, or hex SHA-256) and checks out the [`CrdtDocument`].
    pub fn checkout_ref(&self, reference: &str, replica_id: ReplicaId) -> Result<CrdtDocument> {
        let hash = self.resolve_ref(reference).ok_or_else(|| {
            Hwp2xError::InvalidIndex(format!("audit_log: unknown reference '{reference}'"))
        })?;
        self.checkout_revision(&hash, replica_id)
    }
}
