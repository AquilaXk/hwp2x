//! Track Changes (revision markup) and Author Registry IR.

use crate::units::ColorRef;
use serde::{Deserialize, Serialize};

/// Type of tracked document revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TrackChangeKind {
    #[default]
    Insert,
    Delete,
    Format,
}

impl TrackChangeKind {
    pub fn from_hwpx_str(s: &str) -> Self {
        match s.trim().to_ascii_uppercase().as_str() {
            "DELETE" => Self::Delete,
            "CHARSHAPE" | "PARASHAPE" | "FORMAT" => Self::Format,
            _ => Self::Insert,
        }
    }

    pub const fn to_hwpx_str(self) -> &'static str {
        match self {
            Self::Insert => "INSERT",
            Self::Delete => "DELETE",
            Self::Format => "CHARSHAPE",
        }
    }
}

/// Entry in `DocInfo` track-change table (`0x60` / `<hh:trackChange>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrackChange {
    pub id: u32,
    pub kind: TrackChangeKind,
    /// ISO-8601 or Hancom timestamp string.
    pub date: String,
    pub author_id: u32,
    pub hide: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub char_shape_id: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_shape_id: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Author entry in `DocInfo` track-change author table (`0x61` / `<hh:trackChangeAuthor>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrackChangeAuthor {
    pub id: u32,
    pub name: String,
    pub mark: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<ColorRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Document-wide track-change configuration record (`HWPTAG_TRACKCHANGE` `0x20`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TrackChangeConfig {
    pub flags: u32,
    pub view_mode: TrackChangeViewMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_data: Option<Vec<u8>>,
}

/// Visual rendering mode for tracked changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum TrackChangeViewMode {
    /// Show insertions as normal text and hide deletions.
    #[default]
    Final,
    /// Hide insertions and show deletions as normal text.
    Original,
    /// Show insertions with author-colored underline, deletions with strikethrough, and margin change bars.
    Markup,
}

/// Inline boundary marker emitted in HWPX (`<hp:insertBegin>`, `<hp:deleteEnd>`, etc.).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TrackChangeMarkerKind {
    InsertBegin,
    InsertEnd,
    DeleteBegin,
    DeleteEnd,
}

/// Positioned track-change boundary marker within a paragraph's character stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackChangeMarker {
    /// UTF-16 code-unit offset inside the paragraph.
    pub pos: u32,
    pub tc_id: u32,
    pub kind: TrackChangeMarkerKind,
    pub para_end: bool,
}

/// Resolved tracked-change character span inside a paragraph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrackChangeRange {
    pub start: u32,
    pub end: u32,
    pub tc_id: u32,
    pub kind: TrackChangeKind,
    pub author_id: u32,
    pub date: String,
    pub hide: bool,
}
