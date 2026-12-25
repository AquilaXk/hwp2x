//! Threaded Comment & Review Manager with Automatic Anchor Drift Tracking (`comments`).
//!
//! Manages anchored review comment threads (`Open` / `Resolved`), nested replies,
//! comment editing, multi-criteria filtering, and automatic paragraph/character-offset
//! anchor drift adjustment whenever insertions, deletions, splits, merges, or moves
//! occur anywhere in the document.
//!
//! 100% WASM-safe: all timestamps come from an injectable [`WorkflowClock`].

use crate::document_core::commands::EditCommand;
use crate::document_core::workflow::{LogicalClock, WorkflowClock};
use crate::error::{Hwp2xError, Result};
use crate::model::{Document, FieldControl, FieldKind, InlineControl, Run};
use serde::{Deserialize, Serialize};

/// Lifecycle state of a [`CommentThread`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadStatus {
    #[default]
    Open,
    Resolved,
}

/// Structural document anchor pinning a [`CommentThread`] to a character range inside a paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentAnchor {
    pub section: usize,
    pub paragraph: usize,
    pub start_char: usize,
    pub end_char: usize,
    /// Becomes `true` when the entire anchored span or paragraph is deleted by an edit.
    #[serde(default)]
    pub orphaned: bool,
}

impl CommentAnchor {
    /// Creates a normalized non-orphaned anchor where `start_char <= end_char`.
    pub fn new(section: usize, paragraph: usize, start_char: usize, end_char: usize) -> Self {
        let (s, e) = if start_char <= end_char {
            (start_char, end_char)
        } else {
            (end_char, start_char)
        };
        Self {
            section,
            paragraph,
            start_char: s,
            end_char: e,
            orphaned: false,
        }
    }

    /// Creates a zero-width caret anchor at `(section, paragraph, char_offset)`.
    pub fn point(section: usize, paragraph: usize, char_offset: usize) -> Self {
        Self::new(section, paragraph, char_offset, char_offset)
    }

    /// Character length of the anchored span.
    pub const fn char_len(&self) -> usize {
        self.end_char.saturating_sub(self.start_char)
    }
}

/// A single comment or reply inside a [`CommentThread`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: u64,
    pub author: String,
    pub body: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<u64>,
}

/// A threaded review discussion anchored to a specific span in a [`Document`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentThread {
    pub id: u64,
    pub anchor: CommentAnchor,
    pub status: ThreadStatus,
    pub comments: Vec<Comment>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_at: Option<String>,
}

impl CommentThread {
    /// Returns the root (initial) comment in this thread.
    pub fn root_comment(&self) -> Option<&Comment> {
        self.comments.first()
    }

    /// Returns all replies after the root comment.
    pub fn replies(&self) -> &[Comment] {
        if self.comments.len() > 1 {
            &self.comments[1..]
        } else {
            &[]
        }
    }

    /// Returns `true` if `author` authored any comment in this thread.
    pub fn has_author(&self, author: &str) -> bool {
        self.comments.iter().any(|c| c.author == author)
    }
}

/// Edit event fed into the Anchor Drift Tracker to keep all comment anchors aligned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AnchorEditEvent {
    InsertText {
        section: usize,
        paragraph: usize,
        char_offset: usize,
        char_len: usize,
    },
    DeleteText {
        section: usize,
        paragraph: usize,
        char_offset: usize,
        char_len: usize,
    },
    ReplaceText {
        section: usize,
        paragraph: usize,
        char_offset: usize,
        deleted_len: usize,
        inserted_len: usize,
    },
    InsertParagraph {
        section: usize,
        index: usize,
    },
    DeleteParagraph {
        section: usize,
        index: usize,
    },
    SplitParagraph {
        section: usize,
        paragraph: usize,
        char_offset: usize,
    },
    MergeParagraph {
        section: usize,
        paragraph: usize,
        first_para_char_len: usize,
    },
    MoveParagraph {
        section: usize,
        from: usize,
        to: usize,
    },
    SplitSection {
        section: usize,
        paragraph: usize,
    },
    MergeSection {
        section: usize,
        first_section_para_count: usize,
    },
}

/// Manages all threaded review comments and automatically tracks anchor drift across edits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentManager {
    threads: Vec<CommentThread>,
    next_thread_id: u64,
    next_comment_id: u64,
    clock: LogicalClock,
}

impl Default for CommentManager {
    fn default() -> Self {
        Self::new()
    }
}

impl CommentManager {
    /// Creates an empty manager backed by a default deterministic [`LogicalClock`].
    pub fn new() -> Self {
        Self::with_clock(LogicalClock::default())
    }

    /// Creates an empty manager with a customized [`LogicalClock`].
    pub fn with_clock(clock: LogicalClock) -> Self {
        Self {
            threads: Vec::new(),
            next_thread_id: 1,
            next_comment_id: 1,
            clock,
        }
    }

    /// Returns all threads in creation order.
    pub fn threads(&self) -> &[CommentThread] {
        &self.threads
    }

    /// Looks up a thread by ID.
    pub fn get_thread(&self, thread_id: u64) -> Option<&CommentThread> {
        self.threads.iter().find(|t| t.id == thread_id)
    }

    /// Creates a new comment thread anchored at `anchor`, returning its `thread_id`.
    pub fn add_comment(
        &mut self,
        anchor: CommentAnchor,
        author: impl Into<String>,
        body: impl Into<String>,
    ) -> u64 {
        let ts = self.clock.timestamp();
        self.add_comment_at(anchor, author, body, ts)
    }

    /// Creates a new comment thread using an explicit external [`WorkflowClock`].
    pub fn add_comment_with_clock(
        &mut self,
        anchor: CommentAnchor,
        author: impl Into<String>,
        body: impl Into<String>,
        clock: &mut dyn WorkflowClock,
    ) -> u64 {
        let ts = clock.timestamp();
        self.add_comment_at(anchor, author, body, ts)
    }

    fn add_comment_at(
        &mut self,
        anchor: CommentAnchor,
        author: impl Into<String>,
        body: impl Into<String>,
        ts: String,
    ) -> u64 {
        let thread_id = self.next_thread_id;
        self.next_thread_id += 1;
        let comment_id = self.next_comment_id;
        self.next_comment_id += 1;

        let root = Comment {
            id: comment_id,
            author: author.into(),
            body: body.into(),
            created_at: ts.clone(),
            edited_at: None,
            parent_id: None,
        };
        self.threads.push(CommentThread {
            id: thread_id,
            anchor,
            status: ThreadStatus::Open,
            comments: vec![root],
            created_at: ts.clone(),
            updated_at: ts,
            resolved_by: None,
            resolved_at: None,
        });
        thread_id
    }

    /// Appends a reply to `thread_id`, returning the newly created `comment_id`.
    pub fn reply_comment(
        &mut self,
        thread_id: u64,
        author: impl Into<String>,
        body: impl Into<String>,
    ) -> Result<u64> {
        let ts = self.clock.timestamp();
        self.reply_comment_at(thread_id, author, body, ts)
    }

    /// Appends a reply using an explicit external [`WorkflowClock`].
    pub fn reply_comment_with_clock(
        &mut self,
        thread_id: u64,
        author: impl Into<String>,
        body: impl Into<String>,
        clock: &mut dyn WorkflowClock,
    ) -> Result<u64> {
        let ts = clock.timestamp();
        self.reply_comment_at(thread_id, author, body, ts)
    }

    fn reply_comment_at(
        &mut self,
        thread_id: u64,
        author: impl Into<String>,
        body: impl Into<String>,
        ts: String,
    ) -> Result<u64> {
        let thread = self
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("Comment thread {thread_id} not found"))
            })?;

        let parent_id = thread.comments.last().map(|c| c.id);
        let comment_id = self.next_comment_id;
        self.next_comment_id += 1;

        thread.comments.push(Comment {
            id: comment_id,
            author: author.into(),
            body: body.into(),
            created_at: ts.clone(),
            edited_at: None,
            parent_id,
        });
        thread.updated_at = ts;
        Ok(comment_id)
    }

    /// Edits the body text of `comment_id` inside `thread_id`.
    pub fn edit_comment(
        &mut self,
        thread_id: u64,
        comment_id: u64,
        new_body: impl Into<String>,
    ) -> Result<()> {
        let ts = self.clock.timestamp();
        self.edit_comment_at(thread_id, comment_id, new_body, ts)
    }

    /// Edits a comment using an explicit external [`WorkflowClock`].
    pub fn edit_comment_with_clock(
        &mut self,
        thread_id: u64,
        comment_id: u64,
        new_body: impl Into<String>,
        clock: &mut dyn WorkflowClock,
    ) -> Result<()> {
        let ts = clock.timestamp();
        self.edit_comment_at(thread_id, comment_id, new_body, ts)
    }

    fn edit_comment_at(
        &mut self,
        thread_id: u64,
        comment_id: u64,
        new_body: impl Into<String>,
        ts: String,
    ) -> Result<()> {
        let thread = self
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("Comment thread {thread_id} not found"))
            })?;
        let comment = thread
            .comments
            .iter_mut()
            .find(|c| c.id == comment_id)
            .ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!(
                    "Comment {comment_id} not found in thread {thread_id}"
                ))
            })?;
        comment.body = new_body.into();
        comment.edited_at = Some(ts.clone());
        thread.updated_at = ts;
        Ok(())
    }

    /// Marks `thread_id` as [`ThreadStatus::Resolved`].
    pub fn resolve_thread(&mut self, thread_id: u64, resolved_by: impl Into<String>) -> Result<()> {
        let ts = self.clock.timestamp();
        let thread = self
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("Comment thread {thread_id} not found"))
            })?;
        thread.status = ThreadStatus::Resolved;
        thread.resolved_by = Some(resolved_by.into());
        thread.resolved_at = Some(ts.clone());
        thread.updated_at = ts;
        Ok(())
    }

    /// Reopens a previously resolved thread back to [`ThreadStatus::Open`].
    pub fn reopen_thread(&mut self, thread_id: u64) -> Result<()> {
        let ts = self.clock.timestamp();
        let thread = self
            .threads
            .iter_mut()
            .find(|t| t.id == thread_id)
            .ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("Comment thread {thread_id} not found"))
            })?;
        thread.status = ThreadStatus::Open;
        thread.resolved_by = None;
        thread.resolved_at = None;
        thread.updated_at = ts;
        Ok(())
    }

    /// Permanently removes `thread_id`, returning the removed [`CommentThread`].
    pub fn delete_thread(&mut self, thread_id: u64) -> Result<CommentThread> {
        let pos = self
            .threads
            .iter()
            .position(|t| t.id == thread_id)
            .ok_or_else(|| {
                Hwp2xError::InvalidIndex(format!("Comment thread {thread_id} not found"))
            })?;
        Ok(self.threads.remove(pos))
    }

    /// Filters threads where any comment in the thread was authored by `author`.
    pub fn filter_by_author(&self, author: &str) -> Vec<&CommentThread> {
        self.threads
            .iter()
            .filter(|t| t.has_author(author))
            .collect()
    }

    /// Filters threads by [`ThreadStatus`].
    pub fn filter_by_status(&self, status: ThreadStatus) -> Vec<&CommentThread> {
        self.threads.iter().filter(|t| t.status == status).collect()
    }

    /// Combined filter by optional author, status, and section index.
    pub fn filter(
        &self,
        author: Option<&str>,
        status: Option<ThreadStatus>,
        section: Option<usize>,
    ) -> Vec<&CommentThread> {
        self.threads
            .iter()
            .filter(|t| {
                author.is_none_or(|a| t.has_author(a))
                    && status.is_none_or(|st| t.status == st)
                    && section.is_none_or(|s| t.anchor.section == s)
            })
            .collect()
    }

    /// Returns all non-orphaned threads anchored inside `(section, paragraph)`.
    pub fn threads_in_paragraph(&self, section: usize, paragraph: usize) -> Vec<&CommentThread> {
        self.threads
            .iter()
            .filter(|t| {
                !t.anchor.orphaned && t.anchor.section == section && t.anchor.paragraph == paragraph
            })
            .collect()
    }

    /// Returns all threads whose anchors were orphaned by deleting their text or paragraph.
    pub fn orphaned_threads(&self) -> Vec<&CommentThread> {
        self.threads.iter().filter(|t| t.anchor.orphaned).collect()
    }

    // -----------------------------------------------------------------------
    // Anchor Drift Tracker
    // -----------------------------------------------------------------------

    /// Updates all comment anchors in response to an [`AnchorEditEvent`].
    pub fn apply_edit_event(&mut self, event: &AnchorEditEvent) {
        for thread in &mut self.threads {
            drift_anchor(&mut thread.anchor, event);
        }
    }

    /// Convenience helper: tracks a text insertion of `char_len` characters at `(section, paragraph, char_offset)`.
    pub fn track_insert_text(
        &mut self,
        section: usize,
        paragraph: usize,
        char_offset: usize,
        char_len: usize,
    ) {
        self.apply_edit_event(&AnchorEditEvent::InsertText {
            section,
            paragraph,
            char_offset,
            char_len,
        });
    }

    /// Convenience helper: tracks a text deletion of `char_len` characters at `(section, paragraph, char_offset)`.
    pub fn track_delete_text(
        &mut self,
        section: usize,
        paragraph: usize,
        char_offset: usize,
        char_len: usize,
    ) {
        self.apply_edit_event(&AnchorEditEvent::DeleteText {
            section,
            paragraph,
            char_offset,
            char_len,
        });
    }

    /// Convenience helper: tracks a paragraph insertion at `(section, index)`.
    pub fn track_insert_paragraph(&mut self, section: usize, index: usize) {
        self.apply_edit_event(&AnchorEditEvent::InsertParagraph { section, index });
    }

    /// Convenience helper: tracks a paragraph deletion at `(section, index)`.
    pub fn track_delete_paragraph(&mut self, section: usize, index: usize) {
        self.apply_edit_event(&AnchorEditEvent::DeleteParagraph { section, index });
    }

    /// Translates an [`EditCommand`] (given `doc_before`, the document state immediately prior
    /// to executing `cmd`) into anchor drift updates automatically.
    pub fn track_edit_command(&mut self, doc_before: &Document, cmd: &EditCommand) {
        let event = match cmd {
            EditCommand::InsertText {
                section,
                paragraph,
                char_offset,
                text,
            } => Some(AnchorEditEvent::InsertText {
                section: *section,
                paragraph: *paragraph,
                char_offset: *char_offset,
                char_len: text.chars().count(),
            }),
            EditCommand::DeleteText {
                section,
                paragraph,
                char_offset,
                char_len,
            } => Some(AnchorEditEvent::DeleteText {
                section: *section,
                paragraph: *paragraph,
                char_offset: *char_offset,
                char_len: *char_len,
            }),
            EditCommand::ReplaceText {
                section,
                paragraph,
                char_offset,
                char_len,
                replacement,
            } => Some(AnchorEditEvent::ReplaceText {
                section: *section,
                paragraph: *paragraph,
                char_offset: *char_offset,
                deleted_len: *char_len,
                inserted_len: replacement.chars().count(),
            }),
            EditCommand::InsertParagraph { section, index, .. }
            | EditCommand::InsertTable {
                section,
                paragraph_index: index,
                ..
            }
            | EditCommand::InsertEquation {
                section,
                paragraph_index: index,
                ..
            }
            | EditCommand::ImportCsvToTable {
                section,
                paragraph_index: index,
                ..
            } => Some(AnchorEditEvent::InsertParagraph {
                section: *section,
                index: *index,
            }),
            EditCommand::DeleteParagraph { section, index } => {
                Some(AnchorEditEvent::DeleteParagraph {
                    section: *section,
                    index: *index,
                })
            }
            EditCommand::SplitParagraph {
                section,
                paragraph,
                char_offset,
            } => Some(AnchorEditEvent::SplitParagraph {
                section: *section,
                paragraph: *paragraph,
                char_offset: *char_offset,
            }),
            EditCommand::MergeParagraph { section, paragraph } => {
                let first_len = doc_before
                    .sections
                    .get(*section)
                    .and_then(|s| s.paragraphs.get(*paragraph))
                    .map(|p| p.plain_text().chars().count())
                    .unwrap_or(0);
                Some(AnchorEditEvent::MergeParagraph {
                    section: *section,
                    paragraph: *paragraph,
                    first_para_char_len: first_len,
                })
            }
            EditCommand::MoveParagraph { section, from, to } => {
                Some(AnchorEditEvent::MoveParagraph {
                    section: *section,
                    from: *from,
                    to: *to,
                })
            }
            EditCommand::SplitSection { section, paragraph } => {
                Some(AnchorEditEvent::SplitSection {
                    section: *section,
                    paragraph: *paragraph,
                })
            }
            EditCommand::MergeSection { section } => {
                let first_para_count = doc_before
                    .sections
                    .get(*section)
                    .map(|s| s.paragraphs.len())
                    .unwrap_or(0);
                Some(AnchorEditEvent::MergeSection {
                    section: *section,
                    first_section_para_count: first_para_count,
                })
            }
            _ => None,
        };

        if let Some(ev) = event {
            self.apply_edit_event(&ev);
        }
    }

    // -----------------------------------------------------------------------
    // Interoperability with Hancom Document `MEMO` Fields
    // -----------------------------------------------------------------------

    /// Materializes active (non-orphaned) comment threads as Hancom `MEMO` fields inside `doc`.
    pub fn export_to_document_memos(&self, doc: &mut Document) -> usize {
        let mut exported = 0usize;
        for thread in &self.threads {
            if thread.anchor.orphaned {
                continue;
            }
            let Some(para) = doc
                .sections
                .get_mut(thread.anchor.section)
                .and_then(|s| s.paragraphs.get_mut(thread.anchor.paragraph))
            else {
                continue;
            };
            let root_author = thread
                .root_comment()
                .map(|c| c.author.as_str())
                .unwrap_or("unknown");
            let status_tag = match thread.status {
                ThreadStatus::Open => "open",
                ThreadStatus::Resolved => "resolved",
            };
            let serialized_body = thread
                .comments
                .iter()
                .map(|c| format!("[{} @ {}] {}", c.author, c.created_at, c.body))
                .collect::<Vec<_>>()
                .join("\n");
            para.runs.push(Run::control(
                0,
                InlineControl::Field(FieldControl {
                    kind: FieldKind::Unknown("MEMO".to_string()),
                    name: format!("thread:{}", thread.id),
                    command: root_author.to_string(),
                    instruction: format!(
                        "status={status_tag};span={}..{}",
                        thread.anchor.start_char, thread.anchor.end_char
                    ),
                    text: serialized_body,
                }),
            ));
            exported += 1;
        }
        exported
    }
}

fn drift_anchor(anchor: &mut CommentAnchor, event: &AnchorEditEvent) {
    if anchor.orphaned {
        return;
    }

    match *event {
        AnchorEditEvent::InsertText {
            section,
            paragraph,
            char_offset,
            char_len,
        } => {
            if anchor.section != section || anchor.paragraph != paragraph || char_len == 0 {
                return;
            }
            if char_offset <= anchor.start_char {
                anchor.start_char += char_len;
                anchor.end_char += char_len;
            } else if char_offset < anchor.end_char {
                anchor.end_char += char_len;
            }
        }
        AnchorEditEvent::DeleteText {
            section,
            paragraph,
            char_offset,
            char_len,
        } => {
            if anchor.section != section || anchor.paragraph != paragraph || char_len == 0 {
                return;
            }
            let del_end = char_offset + char_len;
            if del_end <= anchor.start_char {
                // Entire deletion precedes anchor.
                anchor.start_char -= char_len;
                anchor.end_char -= char_len;
            } else if char_offset >= anchor.end_char {
                // Entire deletion follows anchor.
            } else if char_offset <= anchor.start_char && del_end >= anchor.end_char {
                // Entire anchor was deleted.
                anchor.start_char = char_offset;
                anchor.end_char = char_offset;
                anchor.orphaned = true;
            } else if char_offset <= anchor.start_char {
                // Left overlap: char_offset <= start < del_end < end.
                anchor.start_char = char_offset;
                anchor.end_char -= char_len;
            } else if del_end <= anchor.end_char {
                // Strictly inside anchor: start < char_offset < del_end <= end.
                anchor.end_char -= char_len;
            } else {
                // Right overlap: start < char_offset < end < del_end.
                anchor.end_char = char_offset;
            }
        }
        AnchorEditEvent::ReplaceText {
            section,
            paragraph,
            char_offset,
            deleted_len,
            inserted_len,
        } => {
            if anchor.section != section || anchor.paragraph != paragraph {
                return;
            }
            let del_end = char_offset + deleted_len;
            if del_end <= anchor.start_char {
                anchor.start_char = anchor.start_char - deleted_len + inserted_len;
                anchor.end_char = anchor.end_char - deleted_len + inserted_len;
            } else if char_offset >= anchor.end_char {
                // After anchor: no change.
            } else if char_offset <= anchor.start_char && del_end >= anchor.end_char {
                // Replacement completely covered the anchor: re-pin to replacement range if non-empty.
                anchor.start_char = char_offset;
                anchor.end_char = char_offset + inserted_len;
                if inserted_len == 0 {
                    anchor.orphaned = true;
                }
            } else {
                // Partial overlap: apply deletion then insertion.
                drift_anchor(
                    anchor,
                    &AnchorEditEvent::DeleteText {
                        section,
                        paragraph,
                        char_offset,
                        char_len: deleted_len,
                    },
                );
                if !anchor.orphaned {
                    drift_anchor(
                        anchor,
                        &AnchorEditEvent::InsertText {
                            section,
                            paragraph,
                            char_offset,
                            char_len: inserted_len,
                        },
                    );
                }
            }
        }
        AnchorEditEvent::InsertParagraph { section, index } => {
            if anchor.section == section && anchor.paragraph >= index {
                anchor.paragraph += 1;
            }
        }
        AnchorEditEvent::DeleteParagraph { section, index } => {
            if anchor.section != section {
                return;
            }
            if anchor.paragraph == index {
                anchor.orphaned = true;
            } else if anchor.paragraph > index {
                anchor.paragraph -= 1;
            }
        }
        AnchorEditEvent::SplitParagraph {
            section,
            paragraph,
            char_offset,
        } => {
            if anchor.section != section {
                return;
            }
            if anchor.paragraph > paragraph {
                anchor.paragraph += 1;
            } else if anchor.paragraph == paragraph {
                if anchor.start_char >= char_offset {
                    anchor.paragraph += 1;
                    anchor.start_char -= char_offset;
                    anchor.end_char -= char_offset;
                } else if anchor.end_char > char_offset {
                    anchor.end_char = char_offset;
                }
            }
        }
        AnchorEditEvent::MergeParagraph {
            section,
            paragraph,
            first_para_char_len,
        } => {
            if anchor.section != section {
                return;
            }
            if anchor.paragraph == paragraph + 1 {
                anchor.paragraph = paragraph;
                anchor.start_char += first_para_char_len;
                anchor.end_char += first_para_char_len;
            } else if anchor.paragraph > paragraph + 1 {
                anchor.paragraph -= 1;
            }
        }
        AnchorEditEvent::MoveParagraph { section, from, to } => {
            if anchor.section != section || from == to {
                return;
            }
            if anchor.paragraph == from {
                anchor.paragraph = to;
            } else if from < to && anchor.paragraph > from && anchor.paragraph <= to {
                anchor.paragraph -= 1;
            } else if to < from && anchor.paragraph >= to && anchor.paragraph < from {
                anchor.paragraph += 1;
            }
        }
        AnchorEditEvent::SplitSection { section, paragraph } => {
            if anchor.section > section {
                anchor.section += 1;
            } else if anchor.section == section && anchor.paragraph >= paragraph {
                anchor.section += 1;
                anchor.paragraph -= paragraph;
            }
        }
        AnchorEditEvent::MergeSection {
            section,
            first_section_para_count,
        } => {
            if anchor.section == section + 1 {
                anchor.section = section;
                anchor.paragraph += first_section_para_count;
            } else if anchor.section > section + 1 {
                anchor.section -= 1;
            }
        }
    }
}
