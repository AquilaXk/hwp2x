//! High-performance B+ tree Piece Table (`PieceTable`) with dual immutable `Original`
//! and append-only `Add` buffers.
//!
//! Each internal and leaf node maintains aggregated [`TextMetrics`] (UTF-8 byte length,
//! UTF-16 code-unit length, Unicode scalar `char` count, and `'\n'` newline count), and
//! individual pieces are bounded to [`MAX_PIECE_BYTES`] so every query and edit runs in
//! worst-case **O(log N)** even on multi-megabyte documents:
//! - [`PieceTable::insert`]
//! - [`PieceTable::delete`]
//! - [`PieceTable::slice`]
//! - [`PieceTable::line_to_byte`]
//! - [`PieceTable::byte_to_line_col`]
//! - [`PieceTable::utf16_to_byte`] / [`PieceTable::byte_to_utf16`]
//! - [`PieceTable::char_to_byte`] / [`PieceTable::byte_to_char`]

use serde::{Deserialize, Serialize};
use std::fmt;
use std::ops::{Add, AddAssign, Range, Sub, SubAssign};
use std::sync::Arc;
use thiserror::Error;

/// Maximum UTF-8 byte length of a single piece.
///
/// Bounding piece size guarantees that scanning within a leaf piece is strictly O(1),
/// keeping metric queries (`byte_to_line_col`, `utf16_to_byte`, `line_to_byte`) O(log N)
/// even when a multi-MB document is loaded as a single `Original` buffer.
pub const MAX_PIECE_BYTES: usize = 1024;

const LEAF_MIN: usize = 8;
const LEAF_MAX: usize = 32;
const INTERNAL_MIN: usize = 4;
const INTERNAL_MAX: usize = 16;

/// Errors returned by [`PieceTable`] operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PieceTableError {
    #[error("byte offset {offset} is out of bounds for length {len}")]
    OutOfBounds { offset: usize, len: usize },
    #[error("byte range {start}..{end} is invalid for length {len}")]
    InvalidRange {
        start: usize,
        end: usize,
        len: usize,
    },
    #[error("byte offset {offset} is not on a UTF-8 character boundary")]
    InvalidCharBoundary { offset: usize },
}

/// Identifies which backing buffer a [`Piece`] slices into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BufferKind {
    /// Immutable initial document buffer.
    Original,
    /// Append-only buffer holding all inserted text.
    Add,
}

/// Aggregated text metrics cached on every piece and B+ tree node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TextMetrics {
    /// UTF-8 byte length.
    pub bytes: usize,
    /// UTF-16 code-unit length (BMP chars = 1, supplementary chars = 2).
    pub utf16: usize,
    /// Unicode scalar value (`char`) count.
    pub chars: usize,
    /// Number of `'\n'` line-feed characters.
    pub newlines: usize,
}

impl TextMetrics {
    pub const ZERO: Self = Self {
        bytes: 0,
        utf16: 0,
        chars: 0,
        newlines: 0,
    };

    /// Computes exact [`TextMetrics`] for a UTF-8 string slice.
    #[inline]
    pub fn of_str(s: &str) -> Self {
        if s.is_ascii() {
            let newlines = s.as_bytes().iter().filter(|&&b| b == b'\n').count();
            let len = s.len();
            return Self {
                bytes: len,
                utf16: len,
                chars: len,
                newlines,
            };
        }
        let mut utf16 = 0usize;
        let mut chars = 0usize;
        let mut newlines = 0usize;
        for ch in s.chars() {
            utf16 += ch.len_utf16();
            chars += 1;
            if ch == '\n' {
                newlines += 1;
            }
        }
        Self {
            bytes: s.len(),
            utf16,
            chars,
            newlines,
        }
    }
}

impl Add for TextMetrics {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Self {
            bytes: self.bytes + rhs.bytes,
            utf16: self.utf16 + rhs.utf16,
            chars: self.chars + rhs.chars,
            newlines: self.newlines + rhs.newlines,
        }
    }
}

impl AddAssign for TextMetrics {
    #[inline]
    fn add_assign(&mut self, rhs: Self) {
        self.bytes += rhs.bytes;
        self.utf16 += rhs.utf16;
        self.chars += rhs.chars;
        self.newlines += rhs.newlines;
    }
}

impl Sub for TextMetrics {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self {
            bytes: self.bytes - rhs.bytes,
            utf16: self.utf16 - rhs.utf16,
            chars: self.chars - rhs.chars,
            newlines: self.newlines - rhs.newlines,
        }
    }
}

impl SubAssign for TextMetrics {
    #[inline]
    fn sub_assign(&mut self, rhs: Self) {
        self.bytes -= rhs.bytes;
        self.utf16 -= rhs.utf16;
        self.chars -= rhs.chars;
        self.newlines -= rhs.newlines;
    }
}

/// 0-indexed line and multi-unit column coordinates returned by [`PieceTable::byte_to_line_col`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineCol {
    /// 0-indexed line number.
    pub line: usize,
    /// 0-indexed UTF-8 byte offset from the start of the line.
    pub byte_col: usize,
    /// 0-indexed Unicode scalar (`char`) column from the start of the line.
    pub char_col: usize,
    /// 0-indexed UTF-16 code-unit column from the start of the line.
    pub utf16_col: usize,
}

/// A contiguous slice into either the immutable `Original` or append-only `Add` buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Piece {
    pub buffer: BufferKind,
    /// Starting byte offset inside the selected buffer.
    pub start: usize,
    /// Cached byte, UTF-16, char, and newline metrics for this slice.
    pub metrics: TextMetrics,
}

impl Piece {
    #[inline]
    pub fn end(&self) -> usize {
        self.start + self.metrics.bytes
    }

    #[inline]
    fn slice_str<'a>(&self, original: &'a str, add: &'a str) -> &'a str {
        let src = match self.buffer {
            BufferKind::Original => original,
            BufferKind::Add => add,
        };
        &src[self.start..self.end()]
    }

    fn split_at(
        &self,
        local_byte: usize,
        abs_offset: usize,
        original: &str,
        add: &str,
    ) -> Result<(Piece, Piece), PieceTableError> {
        debug_assert!(local_byte > 0 && local_byte < self.metrics.bytes);
        let s = self.slice_str(original, add);
        if !s.is_char_boundary(local_byte) {
            return Err(PieceTableError::InvalidCharBoundary { offset: abs_offset });
        }
        let left_metrics = TextMetrics::of_str(&s[..local_byte]);
        let right_metrics = self.metrics - left_metrics;
        Ok((
            Piece {
                buffer: self.buffer,
                start: self.start,
                metrics: left_metrics,
            },
            Piece {
                buffer: self.buffer,
                start: self.start + local_byte,
                metrics: right_metrics,
            },
        ))
    }
}

#[derive(Debug, Clone)]
enum Node {
    Leaf {
        metrics: TextMetrics,
        pieces: Vec<Piece>,
    },
    Internal {
        height: usize,
        metrics: TextMetrics,
        children: Vec<Node>,
    },
}

impl Node {
    #[inline]
    fn metrics(&self) -> TextMetrics {
        match self {
            Node::Leaf { metrics, .. } | Node::Internal { metrics, .. } => *metrics,
        }
    }

    #[inline]
    fn height(&self) -> usize {
        match self {
            Node::Leaf { .. } => 0,
            Node::Internal { height, .. } => *height,
        }
    }

    fn new_leaf(pieces: Vec<Piece>) -> Self {
        debug_assert!(!pieces.is_empty() && pieces.len() <= LEAF_MAX);
        let mut metrics = TextMetrics::ZERO;
        for p in &pieces {
            metrics += p.metrics;
        }
        Node::Leaf { metrics, pieces }
    }

    fn new_internal(height: usize, children: Vec<Node>) -> Self {
        debug_assert!(height >= 1);
        debug_assert!(children.len() >= 2 && children.len() <= INTERNAL_MAX);
        let mut metrics = TextMetrics::ZERO;
        for c in &children {
            debug_assert_eq!(c.height(), height - 1);
            metrics += c.metrics();
        }
        Node::Internal {
            height,
            metrics,
            children,
        }
    }

    fn from_children_opt(height: usize, mut children: Vec<Node>) -> Option<Node> {
        match children.len() {
            0 => None,
            1 => children.pop(),
            _ => Some(Node::new_internal(height, children)),
        }
    }

    /// Tries to coalesce a single newly appended `Add` piece into the piece immediately
    /// ending at `byte_offset` in O(log N) without restructuring the B+ tree.
    fn try_coalesce_at(&mut self, byte_offset: usize, new_piece: Piece) -> bool {
        debug_assert_eq!(new_piece.buffer, BufferKind::Add);
        if byte_offset == 0 {
            return false;
        }
        match self {
            Node::Leaf { metrics, pieces } => {
                let mut acc = 0usize;
                for p in pieces.iter_mut() {
                    let end = acc + p.metrics.bytes;
                    if end == byte_offset {
                        if p.buffer == BufferKind::Add
                            && p.end() == new_piece.start
                            && p.metrics.bytes + new_piece.metrics.bytes <= MAX_PIECE_BYTES
                        {
                            p.metrics += new_piece.metrics;
                            *metrics += new_piece.metrics;
                            return true;
                        }
                        return false;
                    }
                    if end > byte_offset {
                        return false;
                    }
                    acc = end;
                }
                false
            }
            Node::Internal {
                metrics, children, ..
            } => {
                let mut acc = 0usize;
                for child in children.iter_mut() {
                    let end = acc + child.metrics().bytes;
                    if byte_offset <= end {
                        let coalesced = child.try_coalesce_at(byte_offset - acc, new_piece);
                        if coalesced {
                            *metrics += new_piece.metrics;
                        }
                        return coalesced;
                    }
                    acc = end;
                }
                false
            }
        }
    }

    /// Splits this node at `offset` (relative to the start of this node).
    /// `abs_base` is used only for accurate error reporting on invalid UTF-8 boundaries.
    fn split_at(
        self,
        offset: usize,
        abs_base: usize,
        original: &str,
        add: &str,
    ) -> Result<(Option<Node>, Option<Node>), PieceTableError> {
        let total = self.metrics().bytes;
        if offset == 0 {
            return Ok((None, Some(self)));
        }
        if offset == total {
            return Ok((Some(self), None));
        }

        match self {
            Node::Leaf { mut pieces, .. } => {
                let mut acc = 0usize;
                let mut split_idx = 0usize;
                for (i, p) in pieces.iter().enumerate() {
                    let next = acc + p.metrics.bytes;
                    if next > offset {
                        split_idx = i;
                        break;
                    }
                    acc = next;
                }
                let local = offset - acc;
                let mut right_pieces = pieces.split_off(split_idx);
                if local > 0 {
                    let target = right_pieces.remove(0);
                    let (pl, pr) = target.split_at(local, abs_base + offset, original, add)?;
                    pieces.push(pl);
                    right_pieces.insert(0, pr);
                }
                let left = if pieces.is_empty() {
                    None
                } else {
                    Some(Node::new_leaf(pieces))
                };
                let right = if right_pieces.is_empty() {
                    None
                } else {
                    Some(Node::new_leaf(right_pieces))
                };
                Ok((left, right))
            }
            Node::Internal {
                height,
                mut children,
                ..
            } => {
                let mut acc = 0usize;
                let mut split_idx = 0usize;
                for (i, c) in children.iter().enumerate() {
                    let next = acc + c.metrics().bytes;
                    if next > offset {
                        split_idx = i;
                        break;
                    }
                    acc = next;
                }
                let local = offset - acc;
                let mut right_siblings = children.split_off(split_idx);
                let mid = right_siblings.remove(0);
                let (mid_left, mid_right) = mid.split_at(local, abs_base + acc, original, add)?;
                let left_tree = Node::from_children_opt(height, children);
                let right_tree = Node::from_children_opt(height, right_siblings);
                Ok((
                    concat_opt(left_tree, mid_left),
                    concat_opt(mid_right, right_tree),
                ))
            }
        }
    }

    fn piece_count(&self) -> usize {
        match self {
            Node::Leaf { pieces, .. } => pieces.len(),
            Node::Internal { children, .. } => children.iter().map(Node::piece_count).sum(),
        }
    }

    /// Collects UTF-8 text in `[start, end)` relative to this node into `out`.
    fn collect_slice(
        &self,
        start: usize,
        end: usize,
        abs_base: usize,
        original: &str,
        add: &str,
        out: &mut String,
    ) -> Result<(), PieceTableError> {
        if start >= end {
            return Ok(());
        }
        match self {
            Node::Leaf { pieces, .. } => {
                let mut acc = 0usize;
                for p in pieces {
                    let p_end = acc + p.metrics.bytes;
                    if p_end <= start {
                        acc = p_end;
                        continue;
                    }
                    if acc >= end {
                        break;
                    }
                    let lo = start.saturating_sub(acc);
                    let hi = end.min(p_end) - acc;
                    let s = p.slice_str(original, add);
                    if !s.is_char_boundary(lo) {
                        return Err(PieceTableError::InvalidCharBoundary {
                            offset: abs_base + acc + lo,
                        });
                    }
                    if !s.is_char_boundary(hi) {
                        return Err(PieceTableError::InvalidCharBoundary {
                            offset: abs_base + acc + hi,
                        });
                    }
                    out.push_str(&s[lo..hi]);
                    acc = p_end;
                }
                Ok(())
            }
            Node::Internal { children, .. } => {
                let mut acc = 0usize;
                for c in children {
                    let c_end = acc + c.metrics().bytes;
                    if c_end <= start {
                        acc = c_end;
                        continue;
                    }
                    if acc >= end {
                        break;
                    }
                    let lo = start.saturating_sub(acc);
                    let hi = end.min(c_end) - acc;
                    c.collect_slice(lo, hi, abs_base + acc, original, add, out)?;
                    acc = c_end;
                }
                Ok(())
            }
        }
    }

    /// Returns cumulative [`TextMetrics`] strictly before `byte_offset`, or `None` if
    /// `byte_offset` does not fall on a UTF-8 character boundary.
    fn metrics_before_byte(
        &self,
        byte_offset: usize,
        original: &str,
        add: &str,
    ) -> Option<TextMetrics> {
        if byte_offset == 0 {
            return Some(TextMetrics::ZERO);
        }
        if byte_offset == self.metrics().bytes {
            return Some(self.metrics());
        }
        match self {
            Node::Leaf { pieces, .. } => {
                let mut acc = TextMetrics::ZERO;
                for p in pieces {
                    if acc.bytes + p.metrics.bytes < byte_offset {
                        acc += p.metrics;
                    } else if acc.bytes + p.metrics.bytes == byte_offset {
                        acc += p.metrics;
                        return Some(acc);
                    } else {
                        let local = byte_offset - acc.bytes;
                        let s = p.slice_str(original, add);
                        if !s.is_char_boundary(local) {
                            return None;
                        }
                        acc += TextMetrics::of_str(&s[..local]);
                        return Some(acc);
                    }
                }
                None
            }
            Node::Internal { children, .. } => {
                let mut acc = TextMetrics::ZERO;
                for c in children {
                    let cm = c.metrics();
                    if acc.bytes + cm.bytes < byte_offset {
                        acc += cm;
                    } else if acc.bytes + cm.bytes == byte_offset {
                        acc += cm;
                        return Some(acc);
                    } else {
                        let sub = c.metrics_before_byte(byte_offset - acc.bytes, original, add)?;
                        return Some(acc + sub);
                    }
                }
                None
            }
        }
    }

    /// Returns cumulative [`TextMetrics`] at the start of 0-indexed `line`
    /// (i.e. immediately after the `(line - 1)`-th `'\n'`).
    fn metrics_at_line_start(&self, line: usize, original: &str, add: &str) -> Option<TextMetrics> {
        if line == 0 {
            return Some(TextMetrics::ZERO);
        }
        if line > self.metrics().newlines {
            return None;
        }
        // Find the 0-indexed `target_nl = line - 1`-th newline and return metrics including it.
        self.metrics_after_nth_newline(line - 1, original, add)
    }

    fn metrics_after_nth_newline(
        &self,
        nl_index: usize,
        original: &str,
        add: &str,
    ) -> Option<TextMetrics> {
        match self {
            Node::Leaf { pieces, .. } => {
                let mut acc = TextMetrics::ZERO;
                let mut remaining = nl_index;
                for p in pieces {
                    if remaining >= p.metrics.newlines {
                        remaining -= p.metrics.newlines;
                        acc += p.metrics;
                    } else {
                        let s = p.slice_str(original, add);
                        let mut seen = 0usize;
                        for (idx, ch) in s.char_indices() {
                            if ch == '\n' {
                                if seen == remaining {
                                    let after = idx + 1;
                                    acc += TextMetrics::of_str(&s[..after]);
                                    return Some(acc);
                                }
                                seen += 1;
                            }
                        }
                        return None;
                    }
                }
                None
            }
            Node::Internal { children, .. } => {
                let mut acc = TextMetrics::ZERO;
                let mut remaining = nl_index;
                for c in children {
                    let cm = c.metrics();
                    if remaining >= cm.newlines {
                        remaining -= cm.newlines;
                        acc += cm;
                    } else {
                        let sub = c.metrics_after_nth_newline(remaining, original, add)?;
                        return Some(acc + sub);
                    }
                }
                None
            }
        }
    }

    fn utf16_to_byte(
        &self,
        utf16_offset: usize,
        clamp_surrogate: bool,
        original: &str,
        add: &str,
    ) -> Option<usize> {
        let total = self.metrics();
        if utf16_offset == 0 {
            return Some(0);
        }
        if utf16_offset == total.utf16 {
            return Some(total.bytes);
        }
        if utf16_offset > total.utf16 {
            return None;
        }
        match self {
            Node::Leaf { pieces, .. } => {
                let mut byte_acc = 0usize;
                let mut u16_acc = 0usize;
                for p in pieces {
                    if u16_acc + p.metrics.utf16 < utf16_offset {
                        byte_acc += p.metrics.bytes;
                        u16_acc += p.metrics.utf16;
                    } else if u16_acc + p.metrics.utf16 == utf16_offset {
                        return Some(byte_acc + p.metrics.bytes);
                    } else {
                        let target = utf16_offset - u16_acc;
                        let s = p.slice_str(original, add);
                        let mut cur_u16 = 0usize;
                        for (b_idx, ch) in s.char_indices() {
                            if cur_u16 == target {
                                return Some(byte_acc + b_idx);
                            }
                            let step = ch.len_utf16();
                            if cur_u16 + step > target {
                                // `utf16_offset` lands inside a surrogate pair.
                                return if clamp_surrogate {
                                    Some(byte_acc + b_idx)
                                } else {
                                    None
                                };
                            }
                            cur_u16 += step;
                        }
                        if cur_u16 == target {
                            return Some(byte_acc + s.len());
                        }
                        return None;
                    }
                }
                None
            }
            Node::Internal { children, .. } => {
                let mut byte_acc = 0usize;
                let mut u16_acc = 0usize;
                for c in children {
                    let cm = c.metrics();
                    if u16_acc + cm.utf16 < utf16_offset {
                        byte_acc += cm.bytes;
                        u16_acc += cm.utf16;
                    } else if u16_acc + cm.utf16 == utf16_offset {
                        return Some(byte_acc + cm.bytes);
                    } else {
                        let sub = c.utf16_to_byte(
                            utf16_offset - u16_acc,
                            clamp_surrogate,
                            original,
                            add,
                        )?;
                        return Some(byte_acc + sub);
                    }
                }
                None
            }
        }
    }

    fn char_to_byte(&self, char_offset: usize, original: &str, add: &str) -> Option<usize> {
        let total = self.metrics();
        if char_offset == 0 {
            return Some(0);
        }
        if char_offset == total.chars {
            return Some(total.bytes);
        }
        if char_offset > total.chars {
            return None;
        }
        match self {
            Node::Leaf { pieces, .. } => {
                let mut byte_acc = 0usize;
                let mut char_acc = 0usize;
                for p in pieces {
                    if char_acc + p.metrics.chars < char_offset {
                        byte_acc += p.metrics.bytes;
                        char_acc += p.metrics.chars;
                    } else if char_acc + p.metrics.chars == char_offset {
                        return Some(byte_acc + p.metrics.bytes);
                    } else {
                        let target = char_offset - char_acc;
                        let s = p.slice_str(original, add);
                        for (i, (b_idx, _)) in s.char_indices().enumerate() {
                            if i == target {
                                return Some(byte_acc + b_idx);
                            }
                        }
                        return None;
                    }
                }
                None
            }
            Node::Internal { children, .. } => {
                let mut byte_acc = 0usize;
                let mut char_acc = 0usize;
                for c in children {
                    let cm = c.metrics();
                    if char_acc + cm.chars < char_offset {
                        byte_acc += cm.bytes;
                        char_acc += cm.chars;
                    } else if char_acc + cm.chars == char_offset {
                        return Some(byte_acc + cm.bytes);
                    } else {
                        let sub = c.char_to_byte(char_offset - char_acc, original, add)?;
                        return Some(byte_acc + sub);
                    }
                }
                None
            }
        }
    }

    fn push_all_pieces<'a>(&'a self, out: &mut Vec<&'a Piece>) {
        match self {
            Node::Leaf { pieces, .. } => {
                for p in pieces {
                    out.push(p);
                }
            }
            Node::Internal { children, .. } => {
                for c in children {
                    c.push_all_pieces(out);
                }
            }
        }
    }

    fn validate_invariants(
        &self,
        is_root: bool,
        original: &str,
        add: &str,
    ) -> Result<(usize, TextMetrics), String> {
        match self {
            Node::Leaf { metrics, pieces } => {
                if pieces.is_empty() {
                    return Err("empty leaf node".to_string());
                }
                if !is_root && pieces.len() < LEAF_MIN {
                    return Err(format!(
                        "underfull non-root leaf: {} < {}",
                        pieces.len(),
                        LEAF_MIN
                    ));
                }
                if pieces.len() > LEAF_MAX {
                    return Err(format!("overfull leaf: {} > {}", pieces.len(), LEAF_MAX));
                }
                let mut sum = TextMetrics::ZERO;
                for p in pieces {
                    if p.metrics.bytes == 0 {
                        return Err("zero-length piece in leaf".to_string());
                    }
                    let s = p.slice_str(original, add);
                    let actual = TextMetrics::of_str(s);
                    if actual != p.metrics {
                        return Err(format!(
                            "piece metric mismatch: cached {:?} vs actual {:?}",
                            p.metrics, actual
                        ));
                    }
                    sum += p.metrics;
                }
                if sum != *metrics {
                    return Err(format!(
                        "leaf metric mismatch: cached {:?} vs sum {:?}",
                        metrics, sum
                    ));
                }
                Ok((0, sum))
            }
            Node::Internal {
                height,
                metrics,
                children,
            } => {
                if children.len() < 2 {
                    return Err(format!(
                        "internal node has fewer than 2 children: {}",
                        children.len()
                    ));
                }
                if !is_root && children.len() < INTERNAL_MIN {
                    return Err(format!(
                        "underfull non-root internal node: {} < {}",
                        children.len(),
                        INTERNAL_MIN
                    ));
                }
                if children.len() > INTERNAL_MAX {
                    return Err(format!(
                        "overfull internal node: {} > {}",
                        children.len(),
                        INTERNAL_MAX
                    ));
                }
                let mut sum = TextMetrics::ZERO;
                for c in children {
                    let (ch, cm) = c.validate_invariants(false, original, add)?;
                    if ch + 1 != *height {
                        return Err(format!(
                            "child height mismatch: parent {} vs child {}",
                            height, ch
                        ));
                    }
                    sum += cm;
                }
                if sum != *metrics {
                    return Err(format!(
                        "internal metric mismatch: cached {:?} vs sum {:?}",
                        metrics, sum
                    ));
                }
                Ok((*height, sum))
            }
        }
    }
}

/// Merges two nodes of equal height into 1 or 2 valid non-underfull nodes.
fn merge_same_height(left: Node, right: Node) -> (Node, Option<Node>) {
    debug_assert_eq!(left.height(), right.height());
    match (left, right) {
        (
            Node::Leaf {
                mut pieces,
                metrics: lm,
            },
            Node::Leaf {
                pieces: mut rp,
                metrics: rm,
            },
        ) => {
            if pieces.len() + rp.len() <= LEAF_MAX {
                pieces.append(&mut rp);
                (
                    Node::Leaf {
                        metrics: lm + rm,
                        pieces,
                    },
                    None,
                )
            } else {
                pieces.append(&mut rp);
                let mid = pieces.len() / 2;
                let right_half = pieces.split_off(mid);
                (Node::new_leaf(pieces), Some(Node::new_leaf(right_half)))
            }
        }
        (
            Node::Internal {
                height,
                mut children,
                metrics: lm,
            },
            Node::Internal {
                children: mut rc,
                metrics: rm,
                ..
            },
        ) => {
            if children.len() + rc.len() <= INTERNAL_MAX {
                children.append(&mut rc);
                (
                    Node::Internal {
                        height,
                        metrics: lm + rm,
                        children,
                    },
                    None,
                )
            } else {
                children.append(&mut rc);
                let mid = children.len() / 2;
                let right_half = children.split_off(mid);
                (
                    Node::new_internal(height, children),
                    Some(Node::new_internal(height, right_half)),
                )
            }
        }
        _ => unreachable!("same-height nodes always share variant"),
    }
}

/// Pushes `right` (with `right.height() < left.height()`) onto the right spine of `left`.
fn push_right_spine(left: Node, right: Node) -> (Node, Option<Node>) {
    let lh = left.height();
    let rh = right.height();
    debug_assert!(lh > rh);
    match left {
        Node::Internal {
            height,
            mut children,
            ..
        } => {
            let last = children.pop().expect("internal node has children");
            let (n1, maybe_n2) = if height == rh + 1 {
                merge_same_height(last, right)
            } else {
                push_right_spine(last, right)
            };
            children.push(n1);
            if let Some(n2) = maybe_n2 {
                children.push(n2);
            }
            if children.len() <= INTERNAL_MAX {
                (Node::new_internal(height, children), None)
            } else {
                let mid = children.len() / 2;
                let right_half = children.split_off(mid);
                (
                    Node::new_internal(height, children),
                    Some(Node::new_internal(height, right_half)),
                )
            }
        }
        Node::Leaf { .. } => unreachable!("lh > rh implies left is Internal"),
    }
}

/// Pushes `left` (with `left.height() < right.height()`) onto the left spine of `right`.
fn push_left_spine(left: Node, right: Node) -> (Node, Option<Node>) {
    let lh = left.height();
    let rh = right.height();
    debug_assert!(lh < rh);
    match right {
        Node::Internal {
            height,
            mut children,
            ..
        } => {
            let first = children.remove(0);
            let (n1, maybe_n2) = if height == lh + 1 {
                merge_same_height(left, first)
            } else {
                push_left_spine(left, first)
            };
            if let Some(n2) = maybe_n2 {
                children.insert(0, n2);
            }
            children.insert(0, n1);
            if children.len() <= INTERNAL_MAX {
                (Node::new_internal(height, children), None)
            } else {
                let mid = children.len() / 2;
                let right_half = children.split_off(mid);
                (
                    Node::new_internal(height, children),
                    Some(Node::new_internal(height, right_half)),
                )
            }
        }
        Node::Leaf { .. } => unreachable!("lh < rh implies right is Internal"),
    }
}

fn concat_nodes(left: Node, right: Node) -> Node {
    let lh = left.height();
    let rh = right.height();
    let (n1, maybe_n2) = if lh == rh {
        merge_same_height(left, right)
    } else if lh > rh {
        push_right_spine(left, right)
    } else {
        push_left_spine(left, right)
    };
    if let Some(n2) = maybe_n2 {
        let new_height = n1.height() + 1;
        Node::new_internal(new_height, vec![n1, n2])
    } else {
        n1
    }
}

fn concat_opt(left: Option<Node>, right: Option<Node>) -> Option<Node> {
    match (left, right) {
        (None, r) => r,
        (l, None) => l,
        (Some(l), Some(r)) => Some(concat_nodes(l, r)),
    }
}

/// Builds a bottom-up balanced B+ tree from a slice of pieces in O(M) time.
fn build_balanced_tree(pieces: Vec<Piece>) -> Option<Node> {
    if pieces.is_empty() {
        return None;
    }
    let mut leaves: Vec<Node> = Vec::with_capacity(pieces.len().div_ceil(LEAF_MAX));
    let mut iter = pieces.into_iter().peekable();
    while iter.peek().is_some() {
        let mut chunk = Vec::with_capacity(LEAF_MAX);
        for _ in 0..LEAF_MAX {
            if let Some(p) = iter.next() {
                chunk.push(p);
            } else {
                break;
            }
        }
        leaves.push(Node::new_leaf(chunk));
    }
    // Balance last leaf if underfull and there are >= 2 leaves.
    if leaves.len() >= 2 {
        let last_len = match leaves.last() {
            Some(Node::Leaf { pieces, .. }) => pieces.len(),
            _ => 0,
        };
        if last_len < LEAF_MIN {
            let last = leaves.pop().expect("has last");
            let prev = leaves.pop().expect("has prev");
            let (a, b) = merge_same_height(prev, last);
            leaves.push(a);
            if let Some(b) = b {
                leaves.push(b);
            }
        }
    }

    let mut level = leaves;
    let mut height = 0usize;
    while level.len() > 1 {
        height += 1;
        let mut next_level: Vec<Node> = Vec::with_capacity(level.len().div_ceil(INTERNAL_MAX));
        let mut it = level.into_iter().peekable();
        while it.peek().is_some() {
            let mut group = Vec::with_capacity(INTERNAL_MAX);
            for _ in 0..INTERNAL_MAX {
                if let Some(n) = it.next() {
                    group.push(n);
                } else {
                    break;
                }
            }
            if group.len() == 1 && !next_level.is_empty() {
                // Borrow from previous group so every internal node has >= INTERNAL_MIN children.
                let orphan = group.pop().expect("single orphan");
                let prev = next_level.pop().expect("has prev");
                let (mut prev_children, _) = match prev {
                    Node::Internal { children, .. } => (children, ()),
                    _ => unreachable!(),
                };
                prev_children.push(orphan);
                let mid = prev_children.len() / 2;
                let right = prev_children.split_off(mid);
                next_level.push(Node::new_internal(height, prev_children));
                next_level.push(Node::new_internal(height, right));
            } else {
                next_level.push(Node::new_internal(height, group));
            }
        }
        // Balance last internal group if underfull and there are >= 2 groups.
        if next_level.len() >= 2 {
            let last_len = match next_level.last() {
                Some(Node::Internal { children, .. }) => children.len(),
                _ => 0,
            };
            if last_len < INTERNAL_MIN {
                let last = next_level.pop().expect("has last");
                let prev = next_level.pop().expect("has prev");
                let (a, b) = merge_same_height(prev, last);
                next_level.push(a);
                if let Some(b) = b {
                    next_level.push(b);
                }
            }
        }
        level = next_level;
    }

    level.pop()
}

/// Splits a UTF-8 slice into bounded-size [`Piece`]s (each `<= MAX_PIECE_BYTES` bytes)
/// aligned on valid UTF-8 character boundaries.
fn chunk_into_pieces(buffer: BufferKind, base_start: usize, text: &str) -> Vec<Piece> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut pieces = Vec::with_capacity(text.len().div_ceil(MAX_PIECE_BYTES));
    let mut offset = 0usize;
    while offset < text.len() {
        let mut end = (offset + MAX_PIECE_BYTES).min(text.len());
        while end > offset && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == offset {
            // Single char > MAX_PIECE_BYTES is impossible in UTF-8 (max 4 bytes), guard anyway.
            end = text[offset..]
                .chars()
                .next()
                .map_or(text.len(), |c| offset + c.len_utf8());
        }
        let slice = &text[offset..end];
        pieces.push(Piece {
            buffer,
            start: base_start + offset,
            metrics: TextMetrics::of_str(slice),
        });
        offset = end;
    }
    pieces
}

/// High-performance Piece-Table Rope backed by a B+ tree over immutable `Original`
/// and append-only `Add` buffers.
#[derive(Debug, Clone)]
pub struct PieceTable {
    original: Arc<str>,
    add: String,
    root: Option<Node>,
}

impl Default for PieceTable {
    fn default() -> Self {
        Self::new()
    }
}

impl From<&str> for PieceTable {
    fn from(value: &str) -> Self {
        Self::from_text(value)
    }
}

impl From<String> for PieceTable {
    fn from(value: String) -> Self {
        Self::from_text(value)
    }
}

impl PieceTable {
    /// Creates an empty [`PieceTable`].
    pub fn new() -> Self {
        Self {
            original: Arc::from(""),
            add: String::new(),
            root: None,
        }
    }

    /// Creates a [`PieceTable`] initialized with immutable `Original` text.
    ///
    /// Text is partitioned into bounded pieces (`<= MAX_PIECE_BYTES`) and loaded into a
    /// balanced B+ tree in O(N) time so subsequent queries and edits are O(log N).
    pub fn from_text(text: impl Into<String>) -> Self {
        let owned = text.into();
        let pieces = chunk_into_pieces(BufferKind::Original, 0, &owned);
        let root = build_balanced_tree(pieces);
        Self {
            original: Arc::from(owned.into_boxed_str()),
            add: String::new(),
            root,
        }
    }

    /// Returns the immutable original buffer.
    #[inline]
    pub fn original_buffer(&self) -> &str {
        &self.original
    }

    /// Returns the append-only add buffer.
    #[inline]
    pub fn add_buffer(&self) -> &str {
        &self.add
    }

    /// Returns aggregate [`TextMetrics`] for the entire document in O(1).
    #[inline]
    pub fn metrics(&self) -> TextMetrics {
        self.root.as_ref().map_or(TextMetrics::ZERO, Node::metrics)
    }

    /// Total UTF-8 byte length in O(1).
    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.metrics().bytes
    }

    /// Alias for [`Self::len_bytes`].
    #[inline]
    pub fn len(&self) -> usize {
        self.len_bytes()
    }

    /// Returns `true` if the buffer contains zero bytes.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len_bytes() == 0
    }

    /// Total UTF-16 code-unit length in O(1).
    #[inline]
    pub fn len_utf16(&self) -> usize {
        self.metrics().utf16
    }

    /// Total Unicode scalar (`char`) count in O(1).
    #[inline]
    pub fn len_chars(&self) -> usize {
        self.metrics().chars
    }

    /// Total number of `'\n'` characters in O(1).
    #[inline]
    pub fn newline_count(&self) -> usize {
        self.metrics().newlines
    }

    /// Total number of lines (`newline_count() + 1`) in O(1).
    #[inline]
    pub fn line_count(&self) -> usize {
        self.metrics().newlines + 1
    }

    /// Number of pieces currently stored across all B+ tree leaves.
    pub fn piece_count(&self) -> usize {
        self.root.as_ref().map_or(0, Node::piece_count)
    }

    /// Height of the internal B+ tree (`0` when empty or single leaf).
    pub fn tree_height(&self) -> usize {
        self.root.as_ref().map_or(0, Node::height)
    }

    /// Inserts `text` at UTF-8 `byte_offset` in O(log N) time.
    ///
    /// Returns an error if `byte_offset > len_bytes()` or does not lie on a UTF-8 char boundary.
    /// Failed calls leave the table and backing buffers untouched.
    pub fn insert(&mut self, byte_offset: usize, text: &str) -> Result<(), PieceTableError> {
        let total = self.len_bytes();
        if byte_offset > total {
            return Err(PieceTableError::OutOfBounds {
                offset: byte_offset,
                len: total,
            });
        }
        if byte_offset < total
            && self
                .root
                .as_ref()
                .and_then(|r| r.metrics_before_byte(byte_offset, &self.original, &self.add))
                .is_none()
        {
            return Err(PieceTableError::InvalidCharBoundary {
                offset: byte_offset,
            });
        }
        if text.is_empty() {
            return Ok(());
        }

        let add_start = self.add.len();
        self.add.push_str(text);
        let new_pieces = chunk_into_pieces(BufferKind::Add, add_start, text);

        // Fast path: coalesce sequential typing directly into the adjacent Add piece in O(log N).
        if new_pieces.len() == 1
            && let Some(root) = self.root.as_mut()
            && root.try_coalesce_at(byte_offset, new_pieces[0])
        {
            return Ok(());
        }

        let mid = build_balanced_tree(new_pieces);
        let existing = self.root.take();
        match existing {
            None => {
                self.root = mid;
                Ok(())
            }
            Some(tree) => {
                let (left, right) = tree.split_at(byte_offset, 0, &self.original, &self.add)?;
                self.root = concat_opt(concat_opt(left, mid), right);
                Ok(())
            }
        }
    }

    /// Deletes the UTF-8 byte `range` in O(log N) time.
    ///
    /// Validates bounds and UTF-8 character boundaries before mutating the tree so errors
    /// leave the table unchanged.
    pub fn delete(&mut self, range: Range<usize>) -> Result<(), PieceTableError> {
        let total = self.len_bytes();
        if range.start > range.end || range.end > total {
            return Err(PieceTableError::InvalidRange {
                start: range.start,
                end: range.end,
                len: total,
            });
        }
        // Validate char boundaries before mutating the tree.
        if let Some(root) = self.root.as_ref() {
            if range.start < total
                && root
                    .metrics_before_byte(range.start, &self.original, &self.add)
                    .is_none()
            {
                return Err(PieceTableError::InvalidCharBoundary {
                    offset: range.start,
                });
            }
            if range.end < total
                && root
                    .metrics_before_byte(range.end, &self.original, &self.add)
                    .is_none()
            {
                return Err(PieceTableError::InvalidCharBoundary { offset: range.end });
            }
        }
        if range.start == range.end {
            return Ok(());
        }
        let Some(tree) = self.root.take() else {
            return Ok(());
        };
        let (left, rest) = tree.split_at(range.start, 0, &self.original, &self.add)?;
        let right = match rest {
            Some(r) => {
                let (_deleted, tail) = r.split_at(
                    range.end - range.start,
                    range.start,
                    &self.original,
                    &self.add,
                )?;
                tail
            }
            None => None,
        };
        self.root = concat_opt(left, right);
        Ok(())
    }

    /// Extracts a UTF-8 substring over `range` in O(log N + K) time.
    pub fn slice(&self, range: Range<usize>) -> Result<String, PieceTableError> {
        let total = self.len_bytes();
        if range.start > range.end || range.end > total {
            return Err(PieceTableError::InvalidRange {
                start: range.start,
                end: range.end,
                len: total,
            });
        }
        if range.start == range.end {
            if range.start < total
                && self
                    .root
                    .as_ref()
                    .and_then(|r| r.metrics_before_byte(range.start, &self.original, &self.add))
                    .is_none()
            {
                return Err(PieceTableError::InvalidCharBoundary {
                    offset: range.start,
                });
            }
            return Ok(String::new());
        }
        let mut out = String::with_capacity(range.end - range.start);
        if let Some(root) = self.root.as_ref() {
            root.collect_slice(
                range.start,
                range.end,
                0,
                &self.original,
                &self.add,
                &mut out,
            )?;
        }
        Ok(out)
    }

    /// Returns the starting UTF-8 byte offset of 0-indexed `line` in O(log N) time.
    ///
    /// Line `0` always starts at byte `0`. Valid lines are `0..line_count()`.
    pub fn line_to_byte(&self, line: usize) -> Option<usize> {
        if line == 0 {
            return Some(0);
        }
        self.root
            .as_ref()?
            .metrics_at_line_start(line, &self.original, &self.add)
            .map(|m| m.bytes)
    }

    /// Returns the byte range `[start, end)` of 0-indexed `line` (including any trailing `'\n'`).
    pub fn line_byte_range(&self, line: usize) -> Option<Range<usize>> {
        let start = self.line_to_byte(line)?;
        let end = self
            .line_to_byte(line + 1)
            .unwrap_or_else(|| self.len_bytes());
        Some(start..end)
    }

    /// Converts a UTF-8 `byte_offset` to 0-indexed [`LineCol`] (line, byte col, char col,
    /// UTF-16 col) in strictly **O(log N)** time — even on single-line multi-MB buffers.
    ///
    /// Returns `None` if `byte_offset > len_bytes()` or is not on a UTF-8 character boundary.
    pub fn byte_to_line_col(&self, byte_offset: usize) -> Option<LineCol> {
        let total = self.len_bytes();
        if byte_offset > total {
            return None;
        }
        if byte_offset == 0 {
            return Some(LineCol {
                line: 0,
                byte_col: 0,
                char_col: 0,
                utf16_col: 0,
            });
        }
        let root = self.root.as_ref()?;
        let at_pos = root.metrics_before_byte(byte_offset, &self.original, &self.add)?;
        let line = at_pos.newlines;
        let at_line_start = root.metrics_at_line_start(line, &self.original, &self.add)?;
        Some(LineCol {
            line,
            byte_col: at_pos.bytes - at_line_start.bytes,
            char_col: at_pos.chars - at_line_start.chars,
            utf16_col: at_pos.utf16 - at_line_start.utf16,
        })
    }

    /// Converts a UTF-16 code-unit offset to its exact UTF-8 byte offset in O(log N) time.
    ///
    /// Returns `None` if `utf16_offset > len_utf16()` or if `utf16_offset` splits a UTF-16
    /// surrogate pair (supplementary Unicode scalar value).
    pub fn utf16_to_byte(&self, utf16_offset: usize) -> Option<usize> {
        if utf16_offset == 0 {
            return Some(0);
        }
        self.root
            .as_ref()?
            .utf16_to_byte(utf16_offset, false, &self.original, &self.add)
    }

    /// Like [`Self::utf16_to_byte`], but clamps an offset landing inside a UTF-16 surrogate
    /// pair down to that character's starting UTF-8 byte offset.
    pub fn utf16_to_byte_floor(&self, utf16_offset: usize) -> Option<usize> {
        if utf16_offset == 0 {
            return Some(0);
        }
        self.root
            .as_ref()?
            .utf16_to_byte(utf16_offset, true, &self.original, &self.add)
    }

    /// Converts a UTF-8 byte offset to its UTF-16 code-unit offset in O(log N) time.
    pub fn byte_to_utf16(&self, byte_offset: usize) -> Option<usize> {
        if byte_offset == 0 {
            return Some(0);
        }
        if byte_offset > self.len_bytes() {
            return None;
        }
        self.root
            .as_ref()?
            .metrics_before_byte(byte_offset, &self.original, &self.add)
            .map(|m| m.utf16)
    }

    /// Converts a 0-indexed Unicode scalar (`char`) offset to its UTF-8 byte offset in O(log N).
    pub fn char_to_byte(&self, char_offset: usize) -> Option<usize> {
        if char_offset == 0 {
            return Some(0);
        }
        self.root
            .as_ref()?
            .char_to_byte(char_offset, &self.original, &self.add)
    }

    /// Converts a UTF-8 byte offset to its 0-indexed Unicode scalar (`char`) offset in O(log N).
    pub fn byte_to_char(&self, byte_offset: usize) -> Option<usize> {
        if byte_offset == 0 {
            return Some(0);
        }
        if byte_offset > self.len_bytes() {
            return None;
        }
        self.root
            .as_ref()?
            .metrics_before_byte(byte_offset, &self.original, &self.add)
            .map(|m| m.chars)
    }

    /// Returns all current piece slices in logical document order without copying text.
    pub fn chunks(&self) -> Vec<&str> {
        let mut pieces = Vec::new();
        if let Some(root) = self.root.as_ref() {
            root.push_all_pieces(&mut pieces);
        }
        pieces
            .into_iter()
            .map(|p| p.slice_str(&self.original, &self.add))
            .collect()
    }

    /// Verifies all internal B+ tree balance and cached metric invariants.
    pub fn validate_invariants(&self) -> Result<(), String> {
        if let Some(root) = self.root.as_ref() {
            root.validate_invariants(true, &self.original, &self.add)?;
        }
        Ok(())
    }
}

impl fmt::Display for PieceTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for chunk in self.chunks() {
            f.write_str(chunk)?;
        }
        Ok(())
    }
}
