//! Document lifecycle, track-changes review, redline diffing, threaded comments,
//! live bookmarks/cross-references/outline management, and enterprise DLP & script/OLE
//! security policy engine (Wave 15).
//!
//! 100% WASM-safe and deterministic: all timestamps are produced via an injectable
//! [`WorkflowClock`] (zero `SystemTime::now()` or OS clock dependencies).

pub mod comments;
pub mod dlp_policy;
pub mod redline;
pub mod review;
pub mod xref_manager;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

pub use comments::{
    AnchorEditEvent, Comment, CommentAnchor, CommentManager, CommentThread, ThreadStatus,
};
pub use dlp_policy::{
    DlpComplianceCertificate, DlpGateKind, DlpGateResult, DlpPolicy, DlpPreset, DlpVerdict,
    DlpViolation, HyperlinkAudit, OleClsidClassification, OleRiskLevel, PiiCategory,
    ScriptRiskAssessment, classify_hwp_script, classify_ole_clsid, classify_ole_clsid_str,
    evaluate_dlp, evaluate_dlp_policy, evaluate_dlp_policy_lossless, format_clsid_bytes,
    parse_clsid_str,
};
pub use redline::{
    RedlineOptions, RedlineResult, RedlineStats, generate_redline_document,
    generate_redline_document_with_clock, generate_redline_lossless, generate_redline_result,
};
pub use review::{
    ChangeScope, DocumentRange, ReviewAction, ReviewReport, TableCellLocation, TrackedChangeEntry,
    accept_all, accept_all_lossless, accept_by_author, accept_by_id, accept_range, list_changes,
    list_changes_lossless, reject_all, reject_all_lossless, reject_by_author, reject_by_id,
    reject_range, sync_lossless_track_changes,
};
pub use xref_manager::{
    BookmarkEntry, BookmarkRenameReport, BrokenReference, BrokenReferenceKind, CaptionCategory,
    CaptionChange, CaptionEntry, CaptionRenumberOptions, CaptionRenumberReport, CrossRefEntry,
    NoteRenumberReport, TocEntry, find_broken_references, generate_list_of_figures,
    generate_list_of_tables, generate_list_of_tables_lossless, generate_toc_outline,
    generate_toc_outline_with_max_level, insert_bookmark, insert_cross_ref, list_bookmarks,
    list_cross_refs, rename_bookmark, render_toc_markdown, renumber_captions,
    renumber_captions_with_options, renumber_notes,
};

/// Injectable deterministic clock for 100% WASM-safe workflow timestamps.
///
/// Implementations never call `std::time::SystemTime::now()` or OS clocks.
pub trait WorkflowClock {
    /// Advances and returns a monotonically increasing logical tick.
    fn tick(&mut self) -> u64;

    /// Returns a deterministic ISO-8601 UTC timestamp string for the next logical tick.
    fn timestamp(&mut self) -> String {
        let t = self.tick();
        format_logical_timestamp(t)
    }

    /// Returns the current tick value without advancing.
    fn current_tick(&self) -> u64;
}

/// Deterministic counter-based logical clock (`2026-01-01T00:00:01Z`, `+1s` per tick).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogicalClock {
    counter: u64,
    /// ISO-8601 date prefix (`YYYY-MM-DD`), defaults to `"2026-01-01"`.
    pub base_date: String,
}

impl Default for LogicalClock {
    fn default() -> Self {
        Self {
            counter: 0,
            base_date: "2026-01-01".to_string(),
        }
    }
}

impl LogicalClock {
    /// Creates a logical clock starting at `initial_counter`.
    pub fn new(initial_counter: u64) -> Self {
        Self {
            counter: initial_counter,
            base_date: "2026-01-01".to_string(),
        }
    }

    /// Creates a logical clock anchored at a specific ISO-8601 date prefix (`YYYY-MM-DD`).
    pub fn with_base_date(initial_counter: u64, base_date: impl Into<String>) -> Self {
        Self {
            counter: initial_counter,
            base_date: base_date.into(),
        }
    }
}

impl WorkflowClock for LogicalClock {
    fn tick(&mut self) -> u64 {
        self.counter = self.counter.saturating_add(1);
        self.counter
    }

    fn timestamp(&mut self) -> String {
        let t = self.tick();
        format_logical_timestamp_with_date(&self.base_date, t)
    }

    fn current_tick(&self) -> u64 {
        self.counter
    }
}

/// Fixed-timestamp clock useful for deterministic snapshots and tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixedClock {
    pub fixed_timestamp: String,
    counter: u64,
}

impl FixedClock {
    pub fn new(timestamp: impl Into<String>) -> Self {
        Self {
            fixed_timestamp: timestamp.into(),
            counter: 0,
        }
    }
}

impl WorkflowClock for FixedClock {
    fn tick(&mut self) -> u64 {
        self.counter = self.counter.saturating_add(1);
        self.counter
    }

    fn timestamp(&mut self) -> String {
        let _ = self.tick();
        self.fixed_timestamp.clone()
    }

    fn current_tick(&self) -> u64 {
        self.counter
    }
}

/// Formats a logical tick into a deterministic ISO-8601 UTC timestamp (`2026-01-01THH:MM:SSZ`).
pub fn format_logical_timestamp(tick: u64) -> String {
    format_logical_timestamp_with_date("2026-01-01", tick)
}

/// Formats a logical tick with a caller-supplied `YYYY-MM-DD` date prefix.
pub fn format_logical_timestamp_with_date(base_date: &str, tick: u64) -> String {
    let secs_in_day = tick % 86_400;
    let hours = secs_in_day / 3_600;
    let minutes = (secs_in_day % 3_600) / 60;
    let seconds = secs_in_day % 60;
    let day_offset = tick / 86_400;
    if day_offset == 0 {
        format!("{base_date}T{hours:02}:{minutes:02}:{seconds:02}Z")
    } else {
        format!("{base_date}+{day_offset}dT{hours:02}:{minutes:02}:{seconds:02}Z")
    }
}
