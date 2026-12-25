//! Configurable Keybinding Engine, Two-Stroke Chord State Machine & Fuzzy Command Palette
//! with Korean 초성 (Choseong) Matching.
//!
//! Supports three authentic built-in presets:
//! - [`KeymapPreset::HancomHwp`]: `Alt+L` char shape, `Alt+T` para shape, `Ctrl+N,T` insert table,
//!   `Ctrl+N,M` equation, `F5` table cell select, `M` merge cells, `S` split cell, `W`/`H` equalize.
//! - [`KeymapPreset::MsWord`]: `Ctrl+B/I/U`, `Ctrl+Shift+L` bullets, `Ctrl+L/E/R/J` align, `Ctrl+D` font.
//! - [`KeymapPreset::MacOs`]: `Cmd+B/I/U`, `Cmd+Z` / `Cmd+Shift+Z`, `Cmd+K` palette, `Cmd+T` font.
//!
//! 100% pure Rust, zero `unsafe`, zero `std::time` (logical monotonic milliseconds for WASM safety).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

/// Default chord sequence expiration timeout in logical milliseconds (2.5 seconds).
pub const DEFAULT_CHORD_TIMEOUT_MS: u64 = 2_500;

/// Maximum number of recent commands tracked for command-palette MRU boosting.
pub const MAX_MRU_HISTORY: usize = 32;

/// Canonical 19 Modern Hangul Choseong (initial consonants) in Unicode U+AC00 order.
pub const HANGUL_CHOSEONG: [char; 19] = [
    'ㄱ', 'ㄲ', 'ㄴ', 'ㄷ', 'ㄸ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅃ', 'ㅅ', 'ㅆ', 'ㅇ', 'ㅈ', 'ㅉ', 'ㅊ', 'ㅋ',
    'ㅌ', 'ㅍ', 'ㅎ',
];

/// Canonical 21 Modern Hangul Jungseong (medial vowels) in Unicode U+AC00 order.
pub const HANGUL_JUNGSEONG: [char; 21] = [
    'ㅏ', 'ㅐ', 'ㅑ', 'ㅒ', 'ㅓ', 'ㅔ', 'ㅕ', 'ㅖ', 'ㅗ', 'ㅘ', 'ㅙ', 'ㅚ', 'ㅛ', 'ㅜ', 'ㅝ', 'ㅞ',
    'ㅟ', 'ㅠ', 'ㅡ', 'ㅢ', 'ㅣ',
];

/// Canonical 28 Modern Hangul Jongseong (final consonants; index 0 = none).
pub const HANGUL_JONGSEONG: [Option<char>; 28] = [
    None,
    Some('ㄱ'),
    Some('ㄲ'),
    Some('ㄳ'),
    Some('ㄴ'),
    Some('ㄵ'),
    Some('ㄶ'),
    Some('ㄷ'),
    Some('ㄹ'),
    Some('ㄺ'),
    Some('ㄻ'),
    Some('ㄼ'),
    Some('ㄽ'),
    Some('ㄾ'),
    Some('ㄿ'),
    Some('ㅀ'),
    Some('ㅁ'),
    Some('ㅂ'),
    Some('ㅄ'),
    Some('ㅅ'),
    Some('ㅆ'),
    Some('ㅇ'),
    Some('ㅈ'),
    Some('ㅊ'),
    Some('ㅋ'),
    Some('ㅌ'),
    Some('ㅍ'),
    Some('ㅎ'),
];

// ---------------------------------------------------------------------------
// Modifier Flags, KeyCode, KeyStroke & Two-Stroke Chord Sequence
// ---------------------------------------------------------------------------

/// Bitmask of keyboard modifiers (`Ctrl`, `Alt`/`Option`, `Shift`, `Meta`/`Cmd`).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct ModifierFlags(pub u8);

impl ModifierFlags {
    pub const NONE: Self = Self(0);
    pub const CTRL: Self = Self(1 << 0);
    pub const ALT: Self = Self(1 << 1);
    pub const SHIFT: Self = Self(1 << 2);
    pub const META: Self = Self(1 << 3);

    #[inline]
    pub const fn new(bits: u8) -> Self {
        Self(bits & 0x0F)
    }

    #[inline]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn ctrl(self) -> Self {
        self.union(Self::CTRL)
    }

    #[inline]
    pub const fn alt(self) -> Self {
        self.union(Self::ALT)
    }

    #[inline]
    pub const fn shift(self) -> Self {
        self.union(Self::SHIFT)
    }

    #[inline]
    pub const fn meta(self) -> Self {
        self.union(Self::META)
    }
}

/// Platform-independent logical key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum KeyCode {
    /// Normalized uppercase ASCII letter (`'A'..='Z'`) or digit (`'0'..='9'`) or symbol.
    Char(char),
    Enter,
    Backspace,
    Delete,
    Tab,
    Escape,
    Space,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Plus,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Comma,
    Period,
    Slash,
    Backslash,
    Semicolon,
    Quote,
    Backquote,
}

impl KeyCode {
    /// Normalize an alphabetic char to uppercase so `Char('t')` and `Char('T')` match identically.
    pub const fn letter(ch: char) -> Self {
        Self::Char(ch.to_ascii_uppercase())
    }

    /// Parse a human-readable key token (case-insensitive).
    pub fn parse(token: &str) -> Option<Self> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return None;
        }
        let upper = trimmed.to_ascii_uppercase();
        match upper.as_str() {
            "ENTER" | "RETURN" => Some(Self::Enter),
            "BACKSPACE" | "BS" => Some(Self::Backspace),
            "DELETE" | "DEL" => Some(Self::Delete),
            "TAB" => Some(Self::Tab),
            "ESC" | "ESCAPE" => Some(Self::Escape),
            "SPACE" => Some(Self::Space),
            "UP" | "ARROWUP" => Some(Self::ArrowUp),
            "DOWN" | "ARROWDOWN" => Some(Self::ArrowDown),
            "LEFT" | "ARROWLEFT" => Some(Self::ArrowLeft),
            "RIGHT" | "ARROWRIGHT" => Some(Self::ArrowRight),
            "HOME" => Some(Self::Home),
            "END" => Some(Self::End),
            "PAGEUP" | "PGUP" => Some(Self::PageUp),
            "PAGEDOWN" | "PGDN" => Some(Self::PageDown),
            "INSERT" | "INS" => Some(Self::Insert),
            "F1" => Some(Self::F1),
            "F2" => Some(Self::F2),
            "F3" => Some(Self::F3),
            "F4" => Some(Self::F4),
            "F5" => Some(Self::F5),
            "F6" => Some(Self::F6),
            "F7" => Some(Self::F7),
            "F8" => Some(Self::F8),
            "F9" => Some(Self::F9),
            "F10" => Some(Self::F10),
            "F11" => Some(Self::F11),
            "F12" => Some(Self::F12),
            "PLUS" | "+" => Some(Self::Plus),
            "MINUS" | "-" => Some(Self::Minus),
            "EQUAL" | "=" => Some(Self::Equal),
            "[" | "BRACKETLEFT" => Some(Self::BracketLeft),
            "]" | "BRACKETRIGHT" => Some(Self::BracketRight),
            "," | "COMMA" => Some(Self::Comma),
            "." | "PERIOD" => Some(Self::Period),
            "/" | "SLASH" => Some(Self::Slash),
            "\\" | "BACKSLASH" => Some(Self::Backslash),
            ";" | "SEMICOLON" => Some(Self::Semicolon),
            "'" | "QUOTE" => Some(Self::Quote),
            "`" | "BACKQUOTE" => Some(Self::Backquote),
            _ => {
                let mut chars = trimmed.chars();
                let ch = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                Some(Self::Char(ch.to_ascii_uppercase()))
            }
        }
    }

    pub fn format_label(self) -> String {
        match self {
            Self::Char(c) => c.to_ascii_uppercase().to_string(),
            Self::Enter => "Enter".to_string(),
            Self::Backspace => "Backspace".to_string(),
            Self::Delete => "Del".to_string(),
            Self::Tab => "Tab".to_string(),
            Self::Escape => "Esc".to_string(),
            Self::Space => "Space".to_string(),
            Self::ArrowUp => "↑".to_string(),
            Self::ArrowDown => "↓".to_string(),
            Self::ArrowLeft => "←".to_string(),
            Self::ArrowRight => "→".to_string(),
            Self::Home => "Home".to_string(),
            Self::End => "End".to_string(),
            Self::PageUp => "PgUp".to_string(),
            Self::PageDown => "PgDn".to_string(),
            Self::Insert => "Ins".to_string(),
            Self::F1 => "F1".to_string(),
            Self::F2 => "F2".to_string(),
            Self::F3 => "F3".to_string(),
            Self::F4 => "F4".to_string(),
            Self::F5 => "F5".to_string(),
            Self::F6 => "F6".to_string(),
            Self::F7 => "F7".to_string(),
            Self::F8 => "F8".to_string(),
            Self::F9 => "F9".to_string(),
            Self::F10 => "F10".to_string(),
            Self::F11 => "F11".to_string(),
            Self::F12 => "F12".to_string(),
            Self::Plus => "+".to_string(),
            Self::Minus => "-".to_string(),
            Self::Equal => "=".to_string(),
            Self::BracketLeft => "[".to_string(),
            Self::BracketRight => "]".to_string(),
            Self::Comma => ",".to_string(),
            Self::Period => ".".to_string(),
            Self::Slash => "/".to_string(),
            Self::Backslash => "\\".to_string(),
            Self::Semicolon => ";".to_string(),
            Self::Quote => "'".to_string(),
            Self::Backquote => "`".to_string(),
        }
    }
}

/// A single physical key press paired with modifier flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyStroke {
    pub key: KeyCode,
    pub modifiers: ModifierFlags,
}

impl KeyStroke {
    pub const fn new(key: KeyCode, modifiers: ModifierFlags) -> Self {
        let normalized_key = match key {
            KeyCode::Char(c) => KeyCode::Char(c.to_ascii_uppercase()),
            other => other,
        };
        Self {
            key: normalized_key,
            modifiers,
        }
    }

    pub const fn plain(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::NONE)
    }

    pub const fn ctrl(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::CTRL)
    }

    pub const fn alt(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::ALT)
    }

    pub const fn shift(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::SHIFT)
    }

    pub const fn cmd(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::META)
    }

    pub const fn ctrl_shift(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::CTRL.union(ModifierFlags::SHIFT))
    }

    pub const fn ctrl_alt(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::CTRL.union(ModifierFlags::ALT))
    }

    pub const fn alt_shift(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::ALT.union(ModifierFlags::SHIFT))
    }

    pub const fn cmd_shift(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::META.union(ModifierFlags::SHIFT))
    }

    pub const fn cmd_alt(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::META.union(ModifierFlags::ALT))
    }

    pub const fn cmd_ctrl(key: KeyCode) -> Self {
        Self::new(key, ModifierFlags::META.union(ModifierFlags::CTRL))
    }

    /// Parse strings like `"Ctrl+N"`, `"Alt+L"`, `"Cmd+Shift+Z"`, `"Ctrl+Alt+1"`, `"F5"`, `"M"`.
    pub fn parse(spec: &str) -> Option<Self> {
        let s = spec.trim();
        if s.is_empty() {
            return None;
        }
        // Handle trailing '+' like "Ctrl++" or "Cmd++"
        let (mod_part, key_part) = if let Some(prefix) = s.strip_suffix("++") {
            (prefix, "+")
        } else if s == "+" {
            ("", "+")
        } else if let Some(idx) = s.rfind('+') {
            (&s[..idx], &s[idx + 1..])
        } else {
            ("", s)
        };

        let mut mods = ModifierFlags::NONE;
        if !mod_part.is_empty() {
            for part in mod_part.split('+') {
                match part.trim().to_ascii_uppercase().as_str() {
                    "" => {}
                    "CTRL" | "CONTROL" => mods = mods.ctrl(),
                    "ALT" | "OPTION" | "OPT" => mods = mods.alt(),
                    "SHIFT" => mods = mods.shift(),
                    "CMD" | "META" | "SUPER" | "COMMAND" => mods = mods.meta(),
                    _ => return None,
                }
            }
        }
        let key = KeyCode::parse(key_part)?;
        Some(Self::new(key, mods))
    }

    pub fn format_human(self, mac_style: bool) -> String {
        if mac_style {
            let mut out = String::new();
            if self.modifiers.contains(ModifierFlags::CTRL) {
                out.push('⌃');
            }
            if self.modifiers.contains(ModifierFlags::ALT) {
                out.push('⌥');
            }
            if self.modifiers.contains(ModifierFlags::SHIFT) {
                out.push('⇧');
            }
            if self.modifiers.contains(ModifierFlags::META) {
                out.push('⌘');
            }
            out.push_str(&self.key.format_label());
            out
        } else {
            let mut parts: Vec<String> = Vec::with_capacity(5);
            if self.modifiers.contains(ModifierFlags::CTRL) {
                parts.push("Ctrl".to_string());
            }
            if self.modifiers.contains(ModifierFlags::ALT) {
                parts.push("Alt".to_string());
            }
            if self.modifiers.contains(ModifierFlags::SHIFT) {
                parts.push("Shift".to_string());
            }
            if self.modifiers.contains(ModifierFlags::META) {
                parts.push("Cmd".to_string());
            }
            parts.push(self.key.format_label());
            parts.join("+")
        }
    }
}

impl fmt::Display for KeyStroke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_human(false))
    }
}

/// Single-stroke or two-stroke chord keybinding sequence (e.g. `Alt+L` or `Ctrl+N,T`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum KeySequence {
    Single(KeyStroke),
    Chord { first: KeyStroke, second: KeyStroke },
}

impl KeySequence {
    pub const fn single(stroke: KeyStroke) -> Self {
        Self::Single(stroke)
    }

    pub const fn chord(first: KeyStroke, second: KeyStroke) -> Self {
        Self::Chord { first, second }
    }

    /// Parse `"Alt+L"` or `"Ctrl+N,T"` or `"Ctrl+N, T"`.
    pub fn parse(spec: &str) -> Option<Self> {
        let s = spec.trim();
        if s.is_empty() {
            return None;
        }
        if let Some((a, b)) = s.split_once(',') {
            let first = KeyStroke::parse(a)?;
            let second = KeyStroke::parse(b)?;
            Some(Self::Chord { first, second })
        } else {
            Some(Self::Single(KeyStroke::parse(s)?))
        }
    }

    pub fn format_human(self, mac_style: bool) -> String {
        match self {
            Self::Single(k) => k.format_human(mac_style),
            Self::Chord { first, second } => {
                format!(
                    "{}, {}",
                    first.format_human(mac_style),
                    second.format_human(mac_style)
                )
            }
        }
    }
}

impl fmt::Display for KeySequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_human(false))
    }
}

// ---------------------------------------------------------------------------
// Context Bitmask & Editor Command Identifiers
// ---------------------------------------------------------------------------

/// Context scope bitmask governing when a keybinding or command is active.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct KeyContextMask(pub u16);

impl KeyContextMask {
    pub const GLOBAL: Self = Self(1 << 0);
    pub const TEXT_EDITOR: Self = Self(1 << 1);
    pub const TABLE_CELL: Self = Self(1 << 2);
    /// Active after pressing `F5` in Hancom HWP or dragging a rectangular cell range (`M`, `S`, `W`, `H`, `C`).
    pub const TABLE_CELL_SELECTED: Self = Self(1 << 3);
    pub const OBJECT_SELECTED: Self = Self(1 << 4);
    pub const EQUATION_EDITOR: Self = Self(1 << 5);
    pub const FIND_BAR_OPEN: Self = Self(1 << 6);
    pub const COMMAND_PALETTE_OPEN: Self = Self(1 << 7);
    pub const HEADER_FOOTER: Self = Self(1 << 8);

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[inline]
    pub const fn contains(self, required: Self) -> bool {
        (self.0 & required.0) == required.0
    }

    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Specificity priority so narrow contexts (`TableCellSelected`) win over `TextEditor` / `Global`.
    pub const fn specificity(self) -> u8 {
        if self.contains(Self::COMMAND_PALETTE_OPEN) {
            10
        } else if self.contains(Self::TABLE_CELL_SELECTED) {
            9
        } else if self.contains(Self::EQUATION_EDITOR) {
            8
        } else if self.contains(Self::OBJECT_SELECTED) {
            7
        } else if self.contains(Self::TABLE_CELL) {
            6
        } else if self.contains(Self::FIND_BAR_OPEN) {
            5
        } else if self.contains(Self::HEADER_FOOTER) {
            4
        } else if self.contains(Self::TEXT_EDITOR) {
            2
        } else {
            1
        }
    }
}

/// Functional category for grouping commands in the Command Palette & Shortcut Reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandCategory {
    File,
    Edit,
    FormatChar,
    FormatPara,
    Insert,
    Table,
    View,
    Navigation,
    Tools,
}

impl CommandCategory {
    pub const fn label_ko(self) -> &'static str {
        match self {
            Self::File => "파일",
            Self::Edit => "편집",
            Self::FormatChar => "글자 서식",
            Self::FormatPara => "문단 서식",
            Self::Insert => "입력",
            Self::Table => "표",
            Self::View => "보기",
            Self::Navigation => "이동/찾기",
            Self::Tools => "도구",
        }
    }

    pub const fn label_en(self) -> &'static str {
        match self {
            Self::File => "File",
            Self::Edit => "Edit",
            Self::FormatChar => "Character Format",
            Self::FormatPara => "Paragraph Format",
            Self::Insert => "Insert",
            Self::Table => "Table",
            Self::View => "View",
            Self::Navigation => "Navigation",
            Self::Tools => "Tools",
        }
    }
}

/// Canonical identifier for every rich-editor command dispatchable via keymap, toolbar, or palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EditorCommandId {
    // File
    SaveDocument,
    ExportPdf,
    PrintDocument,
    // Edit
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    PastePlainText,
    SelectAll,
    DuplicateParagraph,
    DeleteLine,
    MoveParagraphUp,
    MoveParagraphDown,
    InsertPageBreak,
    InsertLineBreak,
    // Character Formatting
    ToggleBold,
    ToggleItalic,
    ToggleUnderline,
    ToggleStrikeout,
    ToggleSuperscript,
    ToggleSubscript,
    IncreaseFontSize,
    DecreaseFontSize,
    OpenCharShapeDialog,
    ClearFormatting,
    CopyFormat,
    PasteFormat,
    // Paragraph Formatting
    OpenParaShapeDialog,
    AlignLeft,
    AlignCenter,
    AlignRight,
    AlignJustify,
    AlignDistribute,
    IncreaseIndent,
    DecreaseIndent,
    ToggleBulletList,
    ToggleNumberList,
    IncreaseLineSpacing,
    DecreaseLineSpacing,
    ApplyHeading1,
    ApplyHeading2,
    ApplyHeading3,
    ApplyNormalStyle,
    // Insert
    InsertTable,
    InsertEquation,
    InsertPicture,
    InsertShape,
    InsertTextBox,
    InsertFootnote,
    InsertEndnote,
    InsertHeaderFooter,
    InsertHyperlink,
    InsertBookmark,
    InsertComment,
    InsertPageNumber,
    // Table (Hancom HWP & Word)
    TableSelectCellF5,
    TableSelectAll,
    TableMergeCells,
    TableSplitCell,
    TableInsertRowAbove,
    TableInsertRowBelow,
    TableInsertColLeft,
    TableInsertColRight,
    TableDeleteRow,
    TableDeleteCol,
    TableEqualizeColWidths,
    TableEqualizeRowHeights,
    TableCellBorderDialog,
    TableAutoSum,
    // Navigation & Search
    OpenFind,
    OpenReplace,
    FindNext,
    FindPrevious,
    GoToPage,
    OpenCommandPalette,
    // View & Tools
    RunKoreanLinter,
    ApplyAllLinterFixes,
    ToggleShowInvisibles,
    ToggleRuler,
    ToggleOutlinePanel,
    ToggleFocusMode,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    ShowDocumentStats,
}

/// Built-in keyboard shortcut presets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeymapPreset {
    /// Hancom HWP classic Korean office shortcuts (`Alt+L`, `Alt+T`, `Ctrl+N,T`, `F5` -> `M`/`S`).
    #[default]
    HancomHwp,
    /// Microsoft Word Windows/Linux shortcuts (`Ctrl+B/I/U`, `Ctrl+Shift+L`, `Ctrl+L/E/R/J`).
    MsWord,
    /// Apple macOS standard shortcuts (`Cmd+B/I/U`, `Cmd+Shift+Z`, `Cmd+K`, `Cmd+T`).
    MacOs,
}

impl KeymapPreset {
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::HancomHwp => "한컴오피스 한글 (HWP)",
            Self::MsWord => "Microsoft Word",
            Self::MacOs => "macOS Standard",
        }
    }

    pub const fn uses_mac_symbols(self) -> bool {
        matches!(self, Self::MacOs)
    }
}

/// Single keybinding entry pairing a [`KeySequence`], [`EditorCommandId`], and active [`KeyContextMask`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyBinding {
    pub sequence: KeySequence,
    pub command: EditorCommandId,
    pub context: KeyContextMask,
    pub user_override: bool,
}

/// Conflict report when two bindings share identical `(sequence, context)` or overlap on a chord prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyConflict {
    pub sequence: KeySequence,
    pub context: KeyContextMask,
    pub existing: EditorCommandId,
    pub conflicting: EditorCommandId,
}

/// Serializable user override entry for saving/loading custom keybindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyOverrideRecord {
    pub sequence: String,
    pub command: Option<EditorCommandId>,
    pub context: KeyContextMask,
}

/// Candidate continuation offered when the user is mid-chord (e.g., pressed `Ctrl+N`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChordCandidate {
    pub second_stroke: KeyStroke,
    pub command: EditorCommandId,
    pub label: String,
}

/// Outcome of feeding a single [`KeyStroke`] into [`KeymapEngine::handle_key`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum ChordDispatchResult {
    Executed {
        command: EditorCommandId,
        matched_sequence: KeySequence,
    },
    ChordPending {
        prefix: KeyStroke,
        candidates: Vec<ChordCandidate>,
    },
    ChordCancelled {
        prefix: KeyStroke,
    },
    Unbound,
}

/// Stateful configurable keymap & two-stroke chord dispatch engine.
#[derive(Debug, Clone)]
pub struct KeymapEngine {
    preset: KeymapPreset,
    bindings: Vec<KeyBinding>,
    pending_prefix: Option<KeyStroke>,
    pending_since_ms: u64,
    chord_timeout_ms: u64,
}

impl Default for KeymapEngine {
    fn default() -> Self {
        Self::with_preset(KeymapPreset::HancomHwp)
    }
}

impl KeymapEngine {
    pub fn with_preset(preset: KeymapPreset) -> Self {
        Self {
            preset,
            bindings: preset_bindings(preset),
            pending_prefix: None,
            pending_since_ms: 0,
            chord_timeout_ms: DEFAULT_CHORD_TIMEOUT_MS,
        }
    }

    pub const fn preset(&self) -> KeymapPreset {
        self.preset
    }

    pub fn set_chord_timeout_ms(&mut self, timeout_ms: u64) {
        self.chord_timeout_ms = timeout_ms.max(100);
    }

    pub const fn chord_timeout_ms(&self) -> u64 {
        self.chord_timeout_ms
    }

    pub const fn pending_prefix(&self) -> Option<KeyStroke> {
        self.pending_prefix
    }

    /// Format pending chord hint (e.g. `"Ctrl+N, ..."`).
    pub fn pending_chord_hint(&self) -> Option<String> {
        self.pending_prefix
            .map(|p| format!("{}, ...", p.format_human(self.preset.uses_mac_symbols())))
    }

    /// Switch active preset while preserving user-override bindings.
    pub fn switch_preset(&mut self, preset: KeymapPreset) {
        let user_overrides: Vec<KeyBinding> = self
            .bindings
            .iter()
            .filter(|b| b.user_override)
            .cloned()
            .collect();
        self.preset = preset;
        self.bindings = preset_bindings(preset);
        for ov in user_overrides {
            self.bind(ov.sequence, ov.command, ov.context);
        }
        self.pending_prefix = None;
    }

    /// Add or override a binding for `(sequence, context)`.
    pub fn bind(
        &mut self,
        sequence: KeySequence,
        command: EditorCommandId,
        context: KeyContextMask,
    ) {
        self.bindings
            .retain(|b| !(b.sequence == sequence && b.context == context));
        self.bindings.push(KeyBinding {
            sequence,
            command,
            context,
            user_override: true,
        });
    }

    /// Remove any binding matching `(sequence, context)`.
    pub fn unbind(&mut self, sequence: KeySequence, context: KeyContextMask) -> bool {
        let before = self.bindings.len();
        self.bindings
            .retain(|b| !(b.sequence == sequence && b.context == context));
        self.bindings.len() < before
    }

    pub fn bindings(&self) -> &[KeyBinding] {
        &self.bindings
    }

    /// Cancel any in-progress chord prefix immediately.
    pub fn cancel_pending_chord(&mut self) -> Option<KeyStroke> {
        self.pending_prefix.take()
    }

    /// Check logical monotonic timestamp and expire a stale pending chord.
    pub fn check_chord_timeout(&mut self, now_ms: u64) -> bool {
        if self.pending_prefix.is_some()
            && now_ms.saturating_sub(self.pending_since_ms) >= self.chord_timeout_ms
        {
            self.pending_prefix = None;
            return true;
        }
        false
    }

    /// Feed a [`KeyStroke`] into the chord state machine under `active_contexts`.
    pub fn handle_key(
        &mut self,
        stroke: KeyStroke,
        active_contexts: KeyContextMask,
        now_ms: u64,
    ) -> ChordDispatchResult {
        // Expire stale pending chord before processing the incoming stroke.
        let _ = self.check_chord_timeout(now_ms);

        // 1. If a chord prefix is pending, resolve the second stroke!
        if let Some(prefix) = self.pending_prefix.take() {
            if stroke == KeyStroke::plain(KeyCode::Escape) {
                return ChordDispatchResult::ChordCancelled { prefix };
            }
            if let Some(binding) = self.find_best_chord(prefix, stroke, active_contexts) {
                return ChordDispatchResult::Executed {
                    command: binding.command,
                    matched_sequence: binding.sequence,
                };
            }
            // Also allow pressing the second stroke without modifiers when the chord binding expects plain char
            // (e.g., user held Ctrl slightly too long: Ctrl+N, Ctrl+T -> matches Ctrl+N, T).
            if stroke.modifiers == prefix.modifiers
                && !stroke.modifiers.is_empty()
                && let Some(binding) =
                    self.find_best_chord(prefix, KeyStroke::plain(stroke.key), active_contexts)
            {
                return ChordDispatchResult::Executed {
                    command: binding.command,
                    matched_sequence: binding.sequence,
                };
            }
            return ChordDispatchResult::ChordCancelled { prefix };
        }

        // 2. Check if `stroke` initiates any two-stroke chord in `active_contexts`.
        let chord_candidates = self.collect_chord_candidates(stroke, active_contexts);
        // Check if there is a higher-specificity single-stroke binding (e.g., inside TableCellSelected)
        let single_match = self.find_best_single(stroke, active_contexts);

        if !chord_candidates.is_empty() {
            // Only let a single stroke shadow a chord prefix if the single stroke has strictly higher specificity.
            let max_chord_spec = self
                .bindings
                .iter()
                .filter(|b| {
                    matches!(b.sequence, KeySequence::Chord { first, .. } if first == stroke)
                        && active_contexts.contains(b.context)
                })
                .map(|b| b.context.specificity())
                .max()
                .unwrap_or(0);

            if let Some(single) = single_match
                && single.context.specificity() > max_chord_spec
            {
                return ChordDispatchResult::Executed {
                    command: single.command,
                    matched_sequence: single.sequence,
                };
            }

            self.pending_prefix = Some(stroke);
            self.pending_since_ms = now_ms;
            return ChordDispatchResult::ChordPending {
                prefix: stroke,
                candidates: chord_candidates,
            };
        }

        // 3. Direct single-stroke match.
        if let Some(binding) = single_match {
            return ChordDispatchResult::Executed {
                command: binding.command,
                matched_sequence: binding.sequence,
            };
        }

        ChordDispatchResult::Unbound
    }

    /// Return the primary human-readable shortcut label for `command` in the active preset.
    pub fn shortcut_for(&self, command: EditorCommandId) -> Option<String> {
        let mac = self.preset.uses_mac_symbols();
        // Prefer user overrides, then first preset binding.
        self.bindings
            .iter()
            .rev()
            .find(|b| b.command == command && b.user_override)
            .or_else(|| self.bindings.iter().find(|b| b.command == command))
            .map(|b| b.sequence.format_human(mac))
    }

    /// Detect duplicate `(sequence, context)` or single-vs-chord prefix collisions.
    pub fn detect_conflicts(&self) -> Vec<KeyConflict> {
        let mut out = Vec::new();
        for (i, a) in self.bindings.iter().enumerate() {
            for b in &self.bindings[(i + 1)..] {
                if a.context == b.context && a.command != b.command {
                    let exact_dup = a.sequence == b.sequence;
                    let prefix_collision = match (a.sequence, b.sequence) {
                        (KeySequence::Single(s), KeySequence::Chord { first, .. })
                        | (KeySequence::Chord { first, .. }, KeySequence::Single(s)) => s == first,
                        _ => false,
                    };
                    if exact_dup || prefix_collision {
                        out.push(KeyConflict {
                            sequence: b.sequence,
                            context: a.context,
                            existing: a.command,
                            conflicting: b.command,
                        });
                    }
                }
            }
        }
        out
    }

    /// Export user overrides as deterministic JSON.
    pub fn export_overrides_json(&self) -> std::result::Result<String, serde_json::Error> {
        let records: Vec<KeyOverrideRecord> = self
            .bindings
            .iter()
            .filter(|b| b.user_override)
            .map(|b| KeyOverrideRecord {
                sequence: b.sequence.format_human(false),
                command: Some(b.command),
                context: b.context,
            })
            .collect();
        serde_json::to_string_pretty(&records)
    }

    /// Import user override records from JSON, applying bindings or unbindings cleanly.
    pub fn import_overrides_json(&mut self, json: &str) -> std::result::Result<usize, String> {
        let records: Vec<KeyOverrideRecord> =
            serde_json::from_str(json).map_err(|e| format!("Invalid keymap override JSON: {e}"))?;
        let mut applied = 0usize;
        for rec in records {
            let seq = KeySequence::parse(&rec.sequence)
                .ok_or_else(|| format!("Invalid key sequence '{}'", rec.sequence))?;
            if let Some(cmd) = rec.command {
                self.bind(seq, cmd, rec.context);
            } else {
                self.unbind(seq, rec.context);
            }
            applied += 1;
        }
        Ok(applied)
    }

    fn find_best_single(
        &self,
        stroke: KeyStroke,
        active_contexts: KeyContextMask,
    ) -> Option<&KeyBinding> {
        self.bindings
            .iter()
            .filter(|b| {
                matches!(b.sequence, KeySequence::Single(s) if s == stroke)
                    && active_contexts.contains(b.context)
            })
            .max_by_key(|b| (b.context.specificity(), u8::from(b.user_override)))
    }

    fn find_best_chord(
        &self,
        first: KeyStroke,
        second: KeyStroke,
        active_contexts: KeyContextMask,
    ) -> Option<&KeyBinding> {
        self.bindings
            .iter()
            .filter(|b| {
                matches!(
                    b.sequence,
                    KeySequence::Chord { first: f, second: s } if f == first && s == second
                ) && active_contexts.contains(b.context)
            })
            .max_by_key(|b| (b.context.specificity(), u8::from(b.user_override)))
    }

    fn collect_chord_candidates(
        &self,
        prefix: KeyStroke,
        active_contexts: KeyContextMask,
    ) -> Vec<ChordCandidate> {
        let mut seen = BTreeMap::<KeyStroke, (u8, EditorCommandId)>::new();
        for b in &self.bindings {
            if let KeySequence::Chord { first, second } = b.sequence
                && first == prefix
                && active_contexts.contains(b.context)
            {
                let spec = b.context.specificity();
                let replace = seen
                    .get(&second)
                    .is_none_or(|(prev_spec, _)| spec >= *prev_spec);
                if replace {
                    seen.insert(second, (spec, b.command));
                }
            }
        }
        let mac = self.preset.uses_mac_symbols();
        seen.into_iter()
            .map(|(second_stroke, (_, command))| ChordCandidate {
                second_stroke,
                command,
                label: format!("{} -> {command:?}", second_stroke.format_human(mac)),
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// 3 Authentic Built-in Presets: HancomHwp, MsWord, MacOs
// ---------------------------------------------------------------------------

fn b_single(stroke: KeyStroke, command: EditorCommandId, context: KeyContextMask) -> KeyBinding {
    KeyBinding {
        sequence: KeySequence::Single(stroke),
        command,
        context,
        user_override: false,
    }
}

fn b_chord(
    first: KeyStroke,
    second: KeyStroke,
    command: EditorCommandId,
    context: KeyContextMask,
) -> KeyBinding {
    KeyBinding {
        sequence: KeySequence::Chord { first, second },
        command,
        context,
        user_override: false,
    }
}

fn preset_bindings(preset: KeymapPreset) -> Vec<KeyBinding> {
    match preset {
        KeymapPreset::HancomHwp => build_hancom_hwp_preset(),
        KeymapPreset::MsWord => build_ms_word_preset(),
        KeymapPreset::MacOs => build_macos_preset(),
    }
}

fn build_hancom_hwp_preset() -> Vec<KeyBinding> {
    let g = KeyContextMask::GLOBAL;
    let t = KeyContextMask::TEXT_EDITOR;
    let tc = KeyContextMask::TABLE_CELL;
    let tcs = KeyContextMask::TABLE_CELL_SELECTED;
    let ctrl_n = KeyStroke::ctrl(KeyCode::letter('N'));
    let ctrl_k = KeyStroke::ctrl(KeyCode::letter('K'));

    vec![
        // File
        b_single(
            KeyStroke::ctrl(KeyCode::letter('S')),
            EditorCommandId::SaveDocument,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('P')),
            EditorCommandId::PrintDocument,
            g,
        ),
        b_single(
            KeyStroke::alt(KeyCode::letter('P')),
            EditorCommandId::ExportPdf,
            g,
        ),
        // Edit
        b_single(
            KeyStroke::ctrl(KeyCode::letter('Z')),
            EditorCommandId::Undo,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('Y')),
            EditorCommandId::Redo,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('Z')),
            EditorCommandId::Redo,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('X')),
            EditorCommandId::Cut,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('C')),
            EditorCommandId::Copy,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('V')),
            EditorCommandId::Paste,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('V')),
            EditorCommandId::PastePlainText,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('A')),
            EditorCommandId::SelectAll,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::Enter),
            EditorCommandId::InsertPageBreak,
            t,
        ),
        b_single(
            KeyStroke::shift(KeyCode::Enter),
            EditorCommandId::InsertLineBreak,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::ArrowUp),
            EditorCommandId::MoveParagraphUp,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::ArrowDown),
            EditorCommandId::MoveParagraphDown,
            t,
        ),
        // Iconic Hancom HWP Character & Paragraph Dialogs & Formatting
        b_single(
            KeyStroke::alt(KeyCode::letter('L')),
            EditorCommandId::OpenCharShapeDialog,
            g,
        ),
        b_single(
            KeyStroke::alt(KeyCode::letter('T')),
            EditorCommandId::OpenParaShapeDialog,
            g,
        ),
        b_single(
            KeyStroke::alt(KeyCode::letter('C')),
            EditorCommandId::CopyFormat,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('B')),
            EditorCommandId::ToggleBold,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('I')),
            EditorCommandId::ToggleItalic,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('U')),
            EditorCommandId::ToggleUnderline,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('E')),
            EditorCommandId::IncreaseFontSize,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('R')),
            EditorCommandId::DecreaseFontSize,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('P')),
            EditorCommandId::ToggleSuperscript,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('S')),
            EditorCommandId::ToggleSubscript,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('L')),
            EditorCommandId::AlignLeft,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('C')),
            EditorCommandId::AlignCenter,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('R')),
            EditorCommandId::AlignRight,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('M')),
            EditorCommandId::AlignJustify,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('T')),
            EditorCommandId::AlignDistribute,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('A')),
            EditorCommandId::IncreaseLineSpacing,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('Z')),
            EditorCommandId::DecreaseLineSpacing,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::Char('1')),
            EditorCommandId::ApplyHeading1,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::Char('2')),
            EditorCommandId::ApplyHeading2,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::Char('3')),
            EditorCommandId::ApplyHeading3,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::Char('0')),
            EditorCommandId::ApplyNormalStyle,
            t,
        ),
        // Iconic Hancom Two-Stroke Input Chords (`Ctrl+N, ...` and `Ctrl+K, ...`)
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('T')),
            EditorCommandId::InsertTable,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('M')),
            EditorCommandId::InsertEquation,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('I')),
            EditorCommandId::InsertPicture,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('G')),
            EditorCommandId::InsertShape,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('B')),
            EditorCommandId::InsertTextBox,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('N')),
            EditorCommandId::InsertFootnote,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('E')),
            EditorCommandId::InsertEndnote,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('H')),
            EditorCommandId::InsertHeaderFooter,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('C')),
            EditorCommandId::InsertComment,
            t,
        ),
        b_chord(
            ctrl_n,
            KeyStroke::plain(KeyCode::letter('P')),
            EditorCommandId::InsertPageNumber,
            t,
        ),
        b_chord(
            ctrl_k,
            KeyStroke::plain(KeyCode::letter('H')),
            EditorCommandId::InsertHyperlink,
            t,
        ),
        b_chord(
            ctrl_k,
            KeyStroke::plain(KeyCode::letter('B')),
            EditorCommandId::InsertBookmark,
            t,
        ),
        b_chord(
            ctrl_k,
            KeyStroke::plain(KeyCode::letter('P')),
            EditorCommandId::OpenCommandPalette,
            g,
        ),
        // Iconic Hancom Table Editing (`F5` selects cell, then single-key `M`, `S`, `W`, `H`, `C`!)
        b_single(
            KeyStroke::plain(KeyCode::F5),
            EditorCommandId::TableSelectCellF5,
            tc,
        ),
        b_single(
            KeyStroke::plain(KeyCode::letter('M')),
            EditorCommandId::TableMergeCells,
            tcs,
        ),
        b_single(
            KeyStroke::plain(KeyCode::letter('S')),
            EditorCommandId::TableSplitCell,
            tcs,
        ),
        b_single(
            KeyStroke::plain(KeyCode::letter('W')),
            EditorCommandId::TableEqualizeColWidths,
            tcs,
        ),
        b_single(
            KeyStroke::plain(KeyCode::letter('H')),
            EditorCommandId::TableEqualizeRowHeights,
            tcs,
        ),
        b_single(
            KeyStroke::plain(KeyCode::letter('C')),
            EditorCommandId::TableCellBorderDialog,
            tcs,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::Enter),
            EditorCommandId::TableInsertRowBelow,
            tcs,
        ),
        b_single(
            KeyStroke::alt(KeyCode::Insert),
            EditorCommandId::TableInsertRowAbove,
            tc,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::Delete),
            EditorCommandId::TableDeleteRow,
            tcs,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('S')),
            EditorCommandId::TableAutoSum,
            tc,
        ),
        // Search, Navigation & Tools
        b_single(
            KeyStroke::ctrl(KeyCode::letter('F')),
            EditorCommandId::OpenFind,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('H')),
            EditorCommandId::OpenReplace,
            g,
        ),
        b_single(KeyStroke::plain(KeyCode::F3), EditorCommandId::FindNext, g),
        b_single(
            KeyStroke::shift(KeyCode::F3),
            EditorCommandId::FindPrevious,
            g,
        ),
        b_single(
            KeyStroke::alt(KeyCode::letter('G')),
            EditorCommandId::GoToPage,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('P')),
            EditorCommandId::OpenCommandPalette,
            g,
        ),
        b_single(
            KeyStroke::plain(KeyCode::F8),
            EditorCommandId::RunKoreanLinter,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::F8),
            EditorCommandId::ApplyAllLinterFixes,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('G')),
            EditorCommandId::ToggleShowInvisibles,
            g,
        ),
        b_single(KeyStroke::ctrl(KeyCode::Plus), EditorCommandId::ZoomIn, g),
        b_single(KeyStroke::ctrl(KeyCode::Minus), EditorCommandId::ZoomOut, g),
        b_single(
            KeyStroke::ctrl(KeyCode::Char('0')),
            EditorCommandId::ZoomReset,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('Q')),
            EditorCommandId::ShowDocumentStats,
            g,
        ),
    ]
}

fn build_ms_word_preset() -> Vec<KeyBinding> {
    let g = KeyContextMask::GLOBAL;
    let t = KeyContextMask::TEXT_EDITOR;
    let tc = KeyContextMask::TABLE_CELL;
    let tcs = KeyContextMask::TABLE_CELL_SELECTED;

    vec![
        // File
        b_single(
            KeyStroke::ctrl(KeyCode::letter('S')),
            EditorCommandId::SaveDocument,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('P')),
            EditorCommandId::PrintDocument,
            g,
        ),
        // Edit
        b_single(
            KeyStroke::ctrl(KeyCode::letter('Z')),
            EditorCommandId::Undo,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('Y')),
            EditorCommandId::Redo,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('X')),
            EditorCommandId::Cut,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('C')),
            EditorCommandId::Copy,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('V')),
            EditorCommandId::Paste,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('V')),
            EditorCommandId::PastePlainText,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('A')),
            EditorCommandId::SelectAll,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::Enter),
            EditorCommandId::InsertPageBreak,
            t,
        ),
        b_single(
            KeyStroke::shift(KeyCode::Enter),
            EditorCommandId::InsertLineBreak,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::ArrowUp),
            EditorCommandId::MoveParagraphUp,
            t,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::ArrowDown),
            EditorCommandId::MoveParagraphDown,
            t,
        ),
        // Character Formatting
        b_single(
            KeyStroke::ctrl(KeyCode::letter('B')),
            EditorCommandId::ToggleBold,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('I')),
            EditorCommandId::ToggleItalic,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('U')),
            EditorCommandId::ToggleUnderline,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('D')),
            EditorCommandId::OpenCharShapeDialog,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::Space),
            EditorCommandId::ClearFormatting,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('C')),
            EditorCommandId::CopyFormat,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('V')),
            EditorCommandId::PasteFormat,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::BracketRight),
            EditorCommandId::IncreaseFontSize,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::BracketLeft),
            EditorCommandId::DecreaseFontSize,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::Plus),
            EditorCommandId::ToggleSuperscript,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::Equal),
            EditorCommandId::ToggleSubscript,
            t,
        ),
        // Paragraph Formatting
        b_single(
            KeyStroke::ctrl(KeyCode::letter('L')),
            EditorCommandId::AlignLeft,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('E')),
            EditorCommandId::AlignCenter,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('R')),
            EditorCommandId::AlignRight,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('J')),
            EditorCommandId::AlignJustify,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('L')),
            EditorCommandId::ToggleBulletList,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('M')),
            EditorCommandId::IncreaseIndent,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('M')),
            EditorCommandId::DecreaseIndent,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::Char('1')),
            EditorCommandId::ApplyHeading1,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::Char('2')),
            EditorCommandId::ApplyHeading2,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::Char('3')),
            EditorCommandId::ApplyHeading3,
            t,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('N')),
            EditorCommandId::ApplyNormalStyle,
            t,
        ),
        // Insert
        b_single(
            KeyStroke::alt(KeyCode::Equal),
            EditorCommandId::InsertEquation,
            t,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('K')),
            EditorCommandId::InsertHyperlink,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::letter('F')),
            EditorCommandId::InsertFootnote,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::letter('D')),
            EditorCommandId::InsertEndnote,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::letter('M')),
            EditorCommandId::InsertComment,
            t,
        ),
        b_single(
            KeyStroke::ctrl_alt(KeyCode::letter('T')),
            EditorCommandId::InsertTable,
            t,
        ),
        // Table
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('M')),
            EditorCommandId::TableMergeCells,
            tcs,
        ),
        b_single(
            KeyStroke::alt_shift(KeyCode::letter('S')),
            EditorCommandId::TableSplitCell,
            tc,
        ),
        // Search, Tools & View
        b_single(
            KeyStroke::ctrl(KeyCode::letter('F')),
            EditorCommandId::OpenFind,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('H')),
            EditorCommandId::OpenReplace,
            g,
        ),
        b_single(KeyStroke::plain(KeyCode::F3), EditorCommandId::FindNext, g),
        b_single(
            KeyStroke::shift(KeyCode::F3),
            EditorCommandId::FindPrevious,
            g,
        ),
        b_single(
            KeyStroke::ctrl(KeyCode::letter('G')),
            EditorCommandId::GoToPage,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('P')),
            EditorCommandId::OpenCommandPalette,
            g,
        ),
        b_single(
            KeyStroke::plain(KeyCode::F7),
            EditorCommandId::RunKoreanLinter,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::Char('8')),
            EditorCommandId::ToggleShowInvisibles,
            g,
        ),
        b_single(KeyStroke::ctrl(KeyCode::Plus), EditorCommandId::ZoomIn, g),
        b_single(KeyStroke::ctrl(KeyCode::Minus), EditorCommandId::ZoomOut, g),
        b_single(
            KeyStroke::ctrl(KeyCode::Char('0')),
            EditorCommandId::ZoomReset,
            g,
        ),
        b_single(
            KeyStroke::ctrl_shift(KeyCode::letter('G')),
            EditorCommandId::ShowDocumentStats,
            g,
        ),
    ]
}

fn build_macos_preset() -> Vec<KeyBinding> {
    let g = KeyContextMask::GLOBAL;
    let t = KeyContextMask::TEXT_EDITOR;
    let tc = KeyContextMask::TABLE_CELL;
    let tcs = KeyContextMask::TABLE_CELL_SELECTED;

    vec![
        // File
        b_single(
            KeyStroke::cmd(KeyCode::letter('S')),
            EditorCommandId::SaveDocument,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('P')),
            EditorCommandId::PrintDocument,
            g,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('E')),
            EditorCommandId::ExportPdf,
            g,
        ),
        // Edit
        b_single(
            KeyStroke::cmd(KeyCode::letter('Z')),
            EditorCommandId::Undo,
            g,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('Z')),
            EditorCommandId::Redo,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('X')),
            EditorCommandId::Cut,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('C')),
            EditorCommandId::Copy,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('V')),
            EditorCommandId::Paste,
            g,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('V')),
            EditorCommandId::PastePlainText,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('A')),
            EditorCommandId::SelectAll,
            t,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::Enter),
            EditorCommandId::InsertPageBreak,
            t,
        ),
        b_single(
            KeyStroke::shift(KeyCode::Enter),
            EditorCommandId::InsertLineBreak,
            t,
        ),
        b_single(
            KeyStroke::cmd_ctrl(KeyCode::ArrowUp),
            EditorCommandId::MoveParagraphUp,
            t,
        ),
        b_single(
            KeyStroke::cmd_ctrl(KeyCode::ArrowDown),
            EditorCommandId::MoveParagraphDown,
            t,
        ),
        // Character Formatting
        b_single(
            KeyStroke::cmd(KeyCode::letter('B')),
            EditorCommandId::ToggleBold,
            t,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('I')),
            EditorCommandId::ToggleItalic,
            t,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('U')),
            EditorCommandId::ToggleUnderline,
            t,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('X')),
            EditorCommandId::ToggleStrikeout,
            t,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('T')),
            EditorCommandId::OpenCharShapeDialog,
            g,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::letter('T')),
            EditorCommandId::OpenParaShapeDialog,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::BracketRight),
            EditorCommandId::IncreaseFontSize,
            t,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::BracketLeft),
            EditorCommandId::DecreaseFontSize,
            t,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::Backslash),
            EditorCommandId::ClearFormatting,
            t,
        ),
        // Paragraph Formatting
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('L')),
            EditorCommandId::AlignLeft,
            t,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('E')),
            EditorCommandId::AlignCenter,
            t,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('R')),
            EditorCommandId::AlignRight,
            t,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('J')),
            EditorCommandId::AlignJustify,
            t,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::Char('8')),
            EditorCommandId::ToggleBulletList,
            t,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::Char('7')),
            EditorCommandId::ToggleNumberList,
            t,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::Char('1')),
            EditorCommandId::ApplyHeading1,
            t,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::Char('2')),
            EditorCommandId::ApplyHeading2,
            t,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::Char('3')),
            EditorCommandId::ApplyHeading3,
            t,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::Char('0')),
            EditorCommandId::ApplyNormalStyle,
            t,
        ),
        // Insert
        b_single(
            KeyStroke::cmd_ctrl(KeyCode::letter('T')),
            EditorCommandId::InsertTable,
            t,
        ),
        b_single(
            KeyStroke::cmd_ctrl(KeyCode::letter('M')),
            EditorCommandId::InsertEquation,
            t,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::letter('F')),
            EditorCommandId::InsertFootnote,
            t,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::letter('K')),
            EditorCommandId::InsertHyperlink,
            t,
        ),
        // Table
        b_single(
            KeyStroke::cmd_ctrl(KeyCode::letter('G')),
            EditorCommandId::TableMergeCells,
            tcs,
        ),
        b_single(
            KeyStroke::cmd_ctrl(KeyCode::letter('S')),
            EditorCommandId::TableSplitCell,
            tc,
        ),
        // Search, Palette, View & Tools
        b_single(
            KeyStroke::cmd(KeyCode::letter('F')),
            EditorCommandId::OpenFind,
            g,
        ),
        b_single(
            KeyStroke::cmd_alt(KeyCode::letter('H')),
            EditorCommandId::OpenReplace,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('G')),
            EditorCommandId::FindNext,
            g,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('G')),
            EditorCommandId::FindPrevious,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::letter('K')),
            EditorCommandId::OpenCommandPalette,
            g,
        ),
        b_single(
            KeyStroke::cmd_shift(KeyCode::letter('P')),
            EditorCommandId::OpenCommandPalette,
            g,
        ),
        b_single(
            KeyStroke::cmd(KeyCode::Semicolon),
            EditorCommandId::RunKoreanLinter,
            g,
        ),
        b_single(KeyStroke::cmd(KeyCode::Plus), EditorCommandId::ZoomIn, g),
        b_single(KeyStroke::cmd(KeyCode::Minus), EditorCommandId::ZoomOut, g),
        b_single(
            KeyStroke::cmd(KeyCode::Char('0')),
            EditorCommandId::ZoomReset,
            g,
        ),
    ]
}

// ---------------------------------------------------------------------------
// Hangul Choseong & Jamo Decomposition Helpers
// ---------------------------------------------------------------------------

/// Decompose a Modern Hangul syllable (`U+AC00..=U+D7A3`) into `(choseong, jungseong, jongseong)`.
#[inline]
pub fn decompose_hangul_syllable(ch: char) -> Option<(char, char, Option<char>)> {
    let cp = ch as u32;
    if !(0xAC00..=0xD7A3).contains(&cp) {
        return None;
    }
    let idx = (cp - 0xAC00) as usize;
    let cho = idx / (21 * 28);
    let jung = (idx % (21 * 28)) / 28;
    let jong = idx % 28;
    Some((
        HANGUL_CHOSEONG[cho],
        HANGUL_JUNGSEONG[jung],
        HANGUL_JONGSEONG[jong],
    ))
}

/// Returns `true` if `ch` is a Hangul Compatibility Consonant Jamo (`ㄱ..ㅎ`, `U+3131..=U+314E`).
#[inline]
pub fn is_hangul_choseong_jamo(ch: char) -> bool {
    HANGUL_CHOSEONG.contains(&ch)
}

/// Extract the initial consonant (초성) of a Hangul syllable, or return `ch` unchanged.
#[inline]
pub fn extract_choseong(ch: char) -> char {
    decompose_hangul_syllable(ch).map_or(ch, |(cho, _, _)| cho)
}

/// Extract a string of choseong characters for every non-whitespace character in `text`.
pub fn to_choseong_string(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .map(extract_choseong)
        .collect()
}

/// Returns `true` if `query` consists exclusively of Hangul choseong jamo (ignoring whitespace).
pub fn is_pure_choseong_query(query: &str) -> bool {
    let mut saw_any = false;
    for ch in query.chars() {
        if ch.is_whitespace() {
            continue;
        }
        if !is_hangul_choseong_jamo(ch) {
            return false;
        }
        saw_any = true;
    }
    saw_any
}

/// Match `query` against `candidate` using Hangul Choseong, prefix, substring, acronym, and fuzzy subsequence.
/// Returns `Some((score, matched_char_indices))` where higher score is better.
pub fn fuzzy_match_korean(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    let q_trimmed = query.trim();
    if q_trimmed.is_empty() {
        return Some((0, Vec::new()));
    }
    let cand_chars: Vec<char> = candidate.chars().collect();
    if cand_chars.is_empty() {
        return None;
    }
    let cand_lower: Vec<char> = cand_chars.iter().map(|c| c.to_ascii_lowercase()).collect();
    let q_lower: Vec<char> = q_trimmed
        .chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if q_lower.is_empty() {
        return Some((0, Vec::new()));
    }

    // 1. Exact case-insensitive match
    let cand_str_lower: String = cand_lower.iter().collect();
    let q_str_lower = q_trimmed.to_ascii_lowercase();
    if cand_str_lower == q_str_lower {
        return Some((1000, (0..cand_chars.len()).collect()));
    }

    // 2. Exact contiguous substring match (including prefix boost)
    if let Some(start_byte) = cand_str_lower.find(&q_str_lower) {
        let start_char = cand_str_lower[..start_byte].chars().count();
        let len_chars = q_str_lower.chars().count();
        let mut score = if start_char == 0 { 850 } else { 700 };
        if start_char > 0 && cand_chars[start_char - 1].is_whitespace() {
            score += 60;
        }
        score -= (cand_chars.len().saturating_sub(len_chars) as i32).min(80);
        let indices = (start_char..(start_char + len_chars)).collect();
        return Some((score, indices));
    }

    // 3. Korean Choseong matching (handles "ㅍㅅㅇ" -> "표 삽입", "ㄱㅈㅁㅇ" -> "글자 모양")
    if is_pure_choseong_query(q_trimmed) {
        let non_ws: Vec<(usize, char)> = cand_chars
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_whitespace())
            .map(|(idx, &c)| (idx, extract_choseong(c)))
            .collect();

        // 3a. Contiguous choseong match (ignoring spaces in candidate)
        if non_ws.len() >= q_lower.len() {
            for start in 0..=(non_ws.len() - q_lower.len()) {
                let mut ok = true;
                for k in 0..q_lower.len() {
                    if non_ws[start + k].1 != q_lower[k] {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    let indices: Vec<usize> = (start..(start + q_lower.len()))
                        .map(|k| non_ws[k].0)
                        .collect();
                    let mut score = if start == 0 { 820 } else { 680 };
                    if non_ws.len() == q_lower.len() {
                        score += 100;
                    }
                    score -= (non_ws.len().saturating_sub(q_lower.len()) as i32 * 4).min(60);
                    return Some((score, indices));
                }
            }
        }

        // 3b. Subsequence choseong match
        let mut matched = Vec::with_capacity(q_lower.len());
        let mut qi = 0usize;
        for &(orig_idx, cho) in &non_ws {
            if qi < q_lower.len() && cho == q_lower[qi] {
                matched.push(orig_idx);
                qi += 1;
            }
        }
        if qi == q_lower.len() {
            let span = matched
                .last()
                .zip(matched.first())
                .map_or(0, |(l, f)| l - f);
            let score = 560 - (span as i32 * 5).min(120);
            return Some((score, matched));
        }
    }

    // 4. General fuzzy subsequence matching (Latin acronyms like "ins tbl" + mixed Hangul/choseong)
    let mut matched = Vec::with_capacity(q_lower.len());
    let mut qi = 0usize;
    let mut score = 400i32;
    let mut prev_match: Option<usize> = None;

    for (idx, &ch) in cand_lower.iter().enumerate() {
        if qi >= q_lower.len() {
            break;
        }
        let target = q_lower[qi];
        let direct = ch == target;
        let cho_hit =
            is_hangul_choseong_jamo(target) && extract_choseong(cand_chars[idx]) == target;
        if direct || cho_hit {
            if idx == 0 || cand_chars[idx - 1].is_whitespace() {
                score += 40;
            }
            if let Some(prev) = prev_match {
                if idx == prev + 1 {
                    score += 30;
                } else {
                    score -= ((idx - prev) as i32 * 3).min(24);
                }
            }
            if direct {
                score += 15;
            }
            matched.push(idx);
            prev_match = Some(idx);
            qi += 1;
        }
    }

    if qi == q_lower.len() {
        score -= (cand_chars.len().saturating_sub(q_lower.len()) as i32 * 2).min(60);
        Some((score.max(10), matched))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Command Palette Registry & Fuzzy Search Engine
// ---------------------------------------------------------------------------

/// Metadata descriptor for one command in [`CommandPalette`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandDescriptor {
    pub id: EditorCommandId,
    pub title_ko: String,
    pub title_en: String,
    pub category: CommandCategory,
    pub keywords: Vec<String>,
    pub description: String,
    pub required_context: KeyContextMask,
}

/// Ranked fuzzy search match returned by [`CommandPalette::search`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaletteSearchResult {
    pub command_id: EditorCommandId,
    pub title_ko: String,
    pub title_en: String,
    pub category: CommandCategory,
    pub shortcut_label: Option<String>,
    pub score: i32,
    pub matched_indices_ko: Vec<usize>,
    pub matched_indices_en: Vec<usize>,
    pub enabled: bool,
}

/// Fuzzy command palette with Korean 초성 search, keyword aliases, and MRU recency boost.
#[derive(Debug, Clone)]
pub struct CommandPalette {
    commands: Vec<CommandDescriptor>,
    mru: VecDeque<EditorCommandId>,
    usage_counts: BTreeMap<EditorCommandId, u32>,
}

impl Default for CommandPalette {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandPalette {
    pub fn new() -> Self {
        Self {
            commands: default_command_catalog(),
            mru: VecDeque::new(),
            usage_counts: BTreeMap::new(),
        }
    }

    pub fn descriptors(&self) -> &[CommandDescriptor] {
        &self.commands
    }

    pub fn descriptor(&self, id: EditorCommandId) -> Option<&CommandDescriptor> {
        self.commands.iter().find(|c| c.id == id)
    }

    /// Register or replace a custom command descriptor.
    pub fn register_command(&mut self, desc: CommandDescriptor) {
        self.commands.retain(|c| c.id != desc.id);
        self.commands.push(desc);
    }

    /// Record execution of `id` to boost future command palette rankings.
    pub fn record_execution(&mut self, id: EditorCommandId) {
        self.mru.retain(|&x| x != id);
        self.mru.push_front(id);
        while self.mru.len() > MAX_MRU_HISTORY {
            self.mru.pop_back();
        }
        *self.usage_counts.entry(id).or_insert(0) += 1;
    }

    pub fn recent_commands(&self) -> Vec<EditorCommandId> {
        self.mru.iter().copied().collect()
    }

    /// Fuzzy-search all registered commands using Korean title, Korean 초성, English title, and keywords.
    pub fn search(
        &self,
        query: &str,
        active_contexts: KeyContextMask,
        keymap: &KeymapEngine,
        limit: usize,
    ) -> Vec<PaletteSearchResult> {
        let q = query.trim();
        let mut scored: Vec<PaletteSearchResult> = Vec::new();

        for desc in &self.commands {
            let enabled = active_contexts.contains(desc.required_context);
            let mru_boost = self
                .mru
                .iter()
                .position(|&id| id == desc.id)
                .map_or(0, |pos| (60 - (pos as i32 * 4)).max(5));
            let freq_boost = self
                .usage_counts
                .get(&desc.id)
                .map_or(0, |&c| (c as i32 * 5).min(40));

            if q.is_empty() {
                let base_score = if enabled { 100 } else { 20 } + mru_boost + freq_boost;
                scored.push(PaletteSearchResult {
                    command_id: desc.id,
                    title_ko: desc.title_ko.clone(),
                    title_en: desc.title_en.clone(),
                    category: desc.category,
                    shortcut_label: keymap.shortcut_for(desc.id),
                    score: base_score,
                    matched_indices_ko: Vec::new(),
                    matched_indices_en: Vec::new(),
                    enabled,
                });
                continue;
            }

            let ko_hit = fuzzy_match_korean(q, &desc.title_ko);
            let en_hit = fuzzy_match_korean(q, &desc.title_en);
            let kw_best = desc
                .keywords
                .iter()
                .filter_map(|kw| fuzzy_match_korean(q, kw).map(|(s, _)| s - 40))
                .max();
            let cat_hit = fuzzy_match_korean(q, desc.category.label_ko())
                .map(|(s, _)| s - 120)
                .max(fuzzy_match_korean(q, desc.category.label_en()).map(|(s, _)| s - 120));

            let best_base = ko_hit
                .as_ref()
                .map(|(s, _)| *s)
                .into_iter()
                .chain(en_hit.as_ref().map(|(s, _)| *s))
                .chain(kw_best)
                .chain(cat_hit)
                .max();

            if let Some(base) = best_base {
                let context_bonus = if enabled { 35 } else { -50 };
                scored.push(PaletteSearchResult {
                    command_id: desc.id,
                    title_ko: desc.title_ko.clone(),
                    title_en: desc.title_en.clone(),
                    category: desc.category,
                    shortcut_label: keymap.shortcut_for(desc.id),
                    score: base + context_bonus + mru_boost + freq_boost,
                    matched_indices_ko: ko_hit.map_or_else(Vec::new, |(_, idx)| idx),
                    matched_indices_en: en_hit.map_or_else(Vec::new, |(_, idx)| idx),
                    enabled,
                });
            }
        }

        scored.sort_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| a.title_ko.cmp(&b.title_ko))
        });
        if limit > 0 && scored.len() > limit {
            scored.truncate(limit);
        }
        scored
    }
}

fn cmd(
    id: EditorCommandId,
    title_ko: &str,
    title_en: &str,
    category: CommandCategory,
    keywords: &[&str],
    required_context: KeyContextMask,
) -> CommandDescriptor {
    CommandDescriptor {
        id,
        title_ko: title_ko.to_string(),
        title_en: title_en.to_string(),
        category,
        keywords: keywords.iter().map(|s| (*s).to_string()).collect(),
        description: format!("{title_ko} ({title_en})"),
        required_context,
    }
}

fn default_command_catalog() -> Vec<CommandDescriptor> {
    let g = KeyContextMask::GLOBAL;
    let t = KeyContextMask::TEXT_EDITOR;
    let tc = KeyContextMask::TABLE_CELL;
    let tcs = KeyContextMask::TABLE_CELL_SELECTED;

    vec![
        // File
        cmd(
            EditorCommandId::SaveDocument,
            "문서 저장",
            "Save Document",
            CommandCategory::File,
            &["save", "저장"],
            g,
        ),
        cmd(
            EditorCommandId::ExportPdf,
            "PDF로 내보내기",
            "Export as PDF",
            CommandCategory::File,
            &["pdf", "내보내기", "변환"],
            g,
        ),
        cmd(
            EditorCommandId::PrintDocument,
            "인쇄",
            "Print Document",
            CommandCategory::File,
            &["print", "출력"],
            g,
        ),
        // Edit
        cmd(
            EditorCommandId::Undo,
            "되돌리기",
            "Undo",
            CommandCategory::Edit,
            &["실행취소", "undo"],
            g,
        ),
        cmd(
            EditorCommandId::Redo,
            "다시 실행",
            "Redo",
            CommandCategory::Edit,
            &["redo", "복구"],
            g,
        ),
        cmd(
            EditorCommandId::Cut,
            "오려두기",
            "Cut",
            CommandCategory::Edit,
            &["잘라내기", "cut"],
            g,
        ),
        cmd(
            EditorCommandId::Copy,
            "복사하기",
            "Copy",
            CommandCategory::Edit,
            &["복사", "copy"],
            g,
        ),
        cmd(
            EditorCommandId::Paste,
            "붙여넣기",
            "Paste",
            CommandCategory::Edit,
            &["붙이기", "paste"],
            g,
        ),
        cmd(
            EditorCommandId::PastePlainText,
            "텍스트만 붙여넣기",
            "Paste Plain Text",
            CommandCategory::Edit,
            &["서식없이", "plain"],
            g,
        ),
        cmd(
            EditorCommandId::SelectAll,
            "모두 선택",
            "Select All",
            CommandCategory::Edit,
            &["전체선택", "all"],
            t,
        ),
        cmd(
            EditorCommandId::DuplicateParagraph,
            "문단 복제",
            "Duplicate Paragraph",
            CommandCategory::Edit,
            &["복제", "duplicate"],
            t,
        ),
        cmd(
            EditorCommandId::DeleteLine,
            "현재 문단 삭제",
            "Delete Paragraph",
            CommandCategory::Edit,
            &["줄삭제", "delete"],
            t,
        ),
        cmd(
            EditorCommandId::MoveParagraphUp,
            "문단 위로 이동",
            "Move Paragraph Up",
            CommandCategory::Edit,
            &["위로", "reorder"],
            t,
        ),
        cmd(
            EditorCommandId::MoveParagraphDown,
            "문단 아래로 이동",
            "Move Paragraph Down",
            CommandCategory::Edit,
            &["아래로", "reorder"],
            t,
        ),
        cmd(
            EditorCommandId::InsertPageBreak,
            "쪽 나누기",
            "Insert Page Break",
            CommandCategory::Insert,
            &["페이지", "pagebreak"],
            t,
        ),
        cmd(
            EditorCommandId::InsertLineBreak,
            "줄 나누기",
            "Insert Line Break",
            CommandCategory::Insert,
            &["강제줄바꿈", "linebreak"],
            t,
        ),
        // Char format
        cmd(
            EditorCommandId::ToggleBold,
            "진하게",
            "Toggle Bold",
            CommandCategory::FormatChar,
            &["굵게", "bold"],
            t,
        ),
        cmd(
            EditorCommandId::ToggleItalic,
            "기울임",
            "Toggle Italic",
            CommandCategory::FormatChar,
            &["이탤릭", "italic"],
            t,
        ),
        cmd(
            EditorCommandId::ToggleUnderline,
            "밑줄",
            "Toggle Underline",
            CommandCategory::FormatChar,
            &["언더라인", "underline"],
            t,
        ),
        cmd(
            EditorCommandId::ToggleStrikeout,
            "취소선",
            "Toggle Strikethrough",
            CommandCategory::FormatChar,
            &["가운데줄", "strike"],
            t,
        ),
        cmd(
            EditorCommandId::ToggleSuperscript,
            "위 첨자",
            "Toggle Superscript",
            CommandCategory::FormatChar,
            &["윗첨자", "sup"],
            t,
        ),
        cmd(
            EditorCommandId::ToggleSubscript,
            "아래 첨자",
            "Toggle Subscript",
            CommandCategory::FormatChar,
            &["아랫첨자", "sub"],
            t,
        ),
        cmd(
            EditorCommandId::IncreaseFontSize,
            "글자 크게",
            "Increase Font Size",
            CommandCategory::FormatChar,
            &["크기키우기", "font"],
            t,
        ),
        cmd(
            EditorCommandId::DecreaseFontSize,
            "글자 작게",
            "Decrease Font Size",
            CommandCategory::FormatChar,
            &["크기줄이기", "font"],
            t,
        ),
        cmd(
            EditorCommandId::OpenCharShapeDialog,
            "글자 모양",
            "Character Shape Dialog",
            CommandCategory::FormatChar,
            &["글꼴", "폰트", "font", "alt+l"],
            g,
        ),
        cmd(
            EditorCommandId::ClearFormatting,
            "서식 지우기",
            "Clear Formatting",
            CommandCategory::FormatChar,
            &["초기화", "clear"],
            t,
        ),
        cmd(
            EditorCommandId::CopyFormat,
            "모양 복사",
            "Copy Formatting",
            CommandCategory::FormatChar,
            &["서식복사", "painter"],
            t,
        ),
        cmd(
            EditorCommandId::PasteFormat,
            "모양 붙여넣기",
            "Paste Formatting",
            CommandCategory::FormatChar,
            &["서식붙여넣기"],
            t,
        ),
        // Para format
        cmd(
            EditorCommandId::OpenParaShapeDialog,
            "문단 모양",
            "Paragraph Shape Dialog",
            CommandCategory::FormatPara,
            &["줄간격", "들여쓰기", "alt+t"],
            g,
        ),
        cmd(
            EditorCommandId::AlignLeft,
            "왼쪽 정렬",
            "Align Left",
            CommandCategory::FormatPara,
            &["좌측정렬", "left"],
            t,
        ),
        cmd(
            EditorCommandId::AlignCenter,
            "가운데 정렬",
            "Align Center",
            CommandCategory::FormatPara,
            &["중앙정렬", "center"],
            t,
        ),
        cmd(
            EditorCommandId::AlignRight,
            "오른쪽 정렬",
            "Align Right",
            CommandCategory::FormatPara,
            &["우측정렬", "right"],
            t,
        ),
        cmd(
            EditorCommandId::AlignJustify,
            "양쪽 정렬",
            "Align Justify",
            CommandCategory::FormatPara,
            &["혼합정렬", "justify"],
            t,
        ),
        cmd(
            EditorCommandId::AlignDistribute,
            "배분 정렬",
            "Align Distribute",
            CommandCategory::FormatPara,
            &["나눔정렬", "distribute"],
            t,
        ),
        cmd(
            EditorCommandId::IncreaseIndent,
            "들여쓰기 늘리기",
            "Increase Indent",
            CommandCategory::FormatPara,
            &["들여쓰기", "indent"],
            t,
        ),
        cmd(
            EditorCommandId::DecreaseIndent,
            "내어쓰기 / 들여쓰기 줄이기",
            "Decrease Indent",
            CommandCategory::FormatPara,
            &["내어쓰기", "outdent"],
            t,
        ),
        cmd(
            EditorCommandId::ToggleBulletList,
            "글머리표 목록",
            "Toggle Bullet List",
            CommandCategory::FormatPara,
            &["불릿", "bullet"],
            t,
        ),
        cmd(
            EditorCommandId::ToggleNumberList,
            "문단 번호 목록",
            "Toggle Numbered List",
            CommandCategory::FormatPara,
            &["번호매기기", "number"],
            t,
        ),
        cmd(
            EditorCommandId::IncreaseLineSpacing,
            "줄 간격 넓게",
            "Increase Line Spacing",
            CommandCategory::FormatPara,
            &["행간", "spacing"],
            t,
        ),
        cmd(
            EditorCommandId::DecreaseLineSpacing,
            "줄 간격 좁게",
            "Decrease Line Spacing",
            CommandCategory::FormatPara,
            &["행간", "spacing"],
            t,
        ),
        cmd(
            EditorCommandId::ApplyHeading1,
            "개요 1 / 제목 1",
            "Apply Heading 1",
            CommandCategory::FormatPara,
            &["h1", "제목1", "개요1"],
            t,
        ),
        cmd(
            EditorCommandId::ApplyHeading2,
            "개요 2 / 제목 2",
            "Apply Heading 2",
            CommandCategory::FormatPara,
            &["h2", "제목2", "개요2"],
            t,
        ),
        cmd(
            EditorCommandId::ApplyHeading3,
            "개요 3 / 제목 3",
            "Apply Heading 3",
            CommandCategory::FormatPara,
            &["h3", "제목3", "개요3"],
            t,
        ),
        cmd(
            EditorCommandId::ApplyNormalStyle,
            "바탕글 스타일",
            "Apply Normal Style",
            CommandCategory::FormatPara,
            &["본문", "normal"],
            t,
        ),
        // Insert
        cmd(
            EditorCommandId::InsertTable,
            "표 삽입",
            "Insert Table",
            CommandCategory::Insert,
            &["테이블", "table", "ctrl+n,t"],
            t,
        ),
        cmd(
            EditorCommandId::InsertEquation,
            "수식 입력",
            "Insert Equation",
            CommandCategory::Insert,
            &["수식", "math", "equation", "ctrl+n,m"],
            t,
        ),
        cmd(
            EditorCommandId::InsertPicture,
            "그림 삽입",
            "Insert Picture",
            CommandCategory::Insert,
            &["이미지", "사진", "image"],
            t,
        ),
        cmd(
            EditorCommandId::InsertShape,
            "도형 삽입",
            "Insert Shape",
            CommandCategory::Insert,
            &["사각형", "원", "shape"],
            t,
        ),
        cmd(
            EditorCommandId::InsertTextBox,
            "글상자 삽입",
            "Insert Text Box",
            CommandCategory::Insert,
            &["텍스트박스", "textbox"],
            t,
        ),
        cmd(
            EditorCommandId::InsertFootnote,
            "각주 넣기",
            "Insert Footnote",
            CommandCategory::Insert,
            &["주석", "footnote"],
            t,
        ),
        cmd(
            EditorCommandId::InsertEndnote,
            "미주 넣기",
            "Insert Endnote",
            CommandCategory::Insert,
            &["끝주", "endnote"],
            t,
        ),
        cmd(
            EditorCommandId::InsertHeaderFooter,
            "머리말/꼬리말",
            "Insert Header/Footer",
            CommandCategory::Insert,
            &["머릿글", "바닥글", "header"],
            t,
        ),
        cmd(
            EditorCommandId::InsertHyperlink,
            "하이퍼링크",
            "Insert Hyperlink",
            CommandCategory::Insert,
            &["링크", "url", "link"],
            t,
        ),
        cmd(
            EditorCommandId::InsertBookmark,
            "책갈피",
            "Insert Bookmark",
            CommandCategory::Insert,
            &["북마크", "bookmark"],
            t,
        ),
        cmd(
            EditorCommandId::InsertComment,
            "메모 넣기",
            "Insert Comment",
            CommandCategory::Insert,
            &["주석", "comment", "memo"],
            t,
        ),
        cmd(
            EditorCommandId::InsertPageNumber,
            "쪽 번호 매기기",
            "Insert Page Number",
            CommandCategory::Insert,
            &["페이지번호", "pagenum"],
            t,
        ),
        // Table
        cmd(
            EditorCommandId::TableSelectCellF5,
            "셀 블록 선택 (F5)",
            "Select Table Cell (F5)",
            CommandCategory::Table,
            &["f5", "셀선택", "블록"],
            tc,
        ),
        cmd(
            EditorCommandId::TableSelectAll,
            "표 전체 선택",
            "Select Entire Table",
            CommandCategory::Table,
            &["표선택"],
            tc,
        ),
        cmd(
            EditorCommandId::TableMergeCells,
            "셀 병합",
            "Merge Table Cells",
            CommandCategory::Table,
            &["셀합치기", "merge"],
            tcs,
        ),
        cmd(
            EditorCommandId::TableSplitCell,
            "셀 나누기",
            "Split Table Cell",
            CommandCategory::Table,
            &["셀분할", "split"],
            tc,
        ),
        cmd(
            EditorCommandId::TableInsertRowAbove,
            "위에 줄 추가",
            "Insert Row Above",
            CommandCategory::Table,
            &["행추가", "row"],
            tc,
        ),
        cmd(
            EditorCommandId::TableInsertRowBelow,
            "아래에 줄 추가",
            "Insert Row Below",
            CommandCategory::Table,
            &["행추가", "row"],
            tc,
        ),
        cmd(
            EditorCommandId::TableInsertColLeft,
            "왼쪽에 칸 추가",
            "Insert Column Left",
            CommandCategory::Table,
            &["열추가", "column"],
            tc,
        ),
        cmd(
            EditorCommandId::TableInsertColRight,
            "오른쪽에 칸 추가",
            "Insert Column Right",
            CommandCategory::Table,
            &["열추가", "column"],
            tc,
        ),
        cmd(
            EditorCommandId::TableDeleteRow,
            "줄 지우기",
            "Delete Table Row",
            CommandCategory::Table,
            &["행삭제", "delete row"],
            tc,
        ),
        cmd(
            EditorCommandId::TableDeleteCol,
            "칸 지우기",
            "Delete Table Column",
            CommandCategory::Table,
            &["열삭제", "delete col"],
            tc,
        ),
        cmd(
            EditorCommandId::TableEqualizeColWidths,
            "셀 너비 같게",
            "Equalize Column Widths",
            CommandCategory::Table,
            &["균등배분", "width"],
            tcs,
        ),
        cmd(
            EditorCommandId::TableEqualizeRowHeights,
            "셀 높이 같게",
            "Equalize Row Heights",
            CommandCategory::Table,
            &["균등배분", "height"],
            tcs,
        ),
        cmd(
            EditorCommandId::TableCellBorderDialog,
            "셀 테두리/배경",
            "Cell Border and Shading",
            CommandCategory::Table,
            &["음영", "border", "fill"],
            tc,
        ),
        cmd(
            EditorCommandId::TableAutoSum,
            "블록 합계 (SUM)",
            "Table Auto Sum",
            CommandCategory::Table,
            &["합계", "수식", "sum"],
            tc,
        ),
        // Navigation
        cmd(
            EditorCommandId::OpenFind,
            "찾기",
            "Find",
            CommandCategory::Navigation,
            &["검색", "find", "search"],
            g,
        ),
        cmd(
            EditorCommandId::OpenReplace,
            "찾아 바꾸기",
            "Find and Replace",
            CommandCategory::Navigation,
            &["치환", "바꾸기", "replace"],
            g,
        ),
        cmd(
            EditorCommandId::FindNext,
            "다음 찾기",
            "Find Next",
            CommandCategory::Navigation,
            &["next"],
            g,
        ),
        cmd(
            EditorCommandId::FindPrevious,
            "이전 찾기",
            "Find Previous",
            CommandCategory::Navigation,
            &["prev"],
            g,
        ),
        cmd(
            EditorCommandId::GoToPage,
            "쪽 이동",
            "Go to Page",
            CommandCategory::Navigation,
            &["페이지이동", "goto"],
            g,
        ),
        cmd(
            EditorCommandId::OpenCommandPalette,
            "명령 팔레트 열기",
            "Open Command Palette",
            CommandCategory::Navigation,
            &["palette", "명령어"],
            g,
        ),
        // Tools & View
        cmd(
            EditorCommandId::RunKoreanLinter,
            "맞춤법 검사",
            "Korean Orthography & Spacing Linter",
            CommandCategory::Tools,
            &["띄어쓰기", "오타", "spell", "lint"],
            g,
        ),
        cmd(
            EditorCommandId::ApplyAllLinterFixes,
            "맞춤법 일괄 수정",
            "Apply All Linter Quick-Fixes",
            CommandCategory::Tools,
            &["모두교정", "fixall"],
            g,
        ),
        cmd(
            EditorCommandId::ToggleShowInvisibles,
            "조판 부호 보기",
            "Toggle Invisible Marks",
            CommandCategory::View,
            &["문단부호", "공백표시"],
            g,
        ),
        cmd(
            EditorCommandId::ToggleRuler,
            "눈금자 보기",
            "Toggle Ruler",
            CommandCategory::View,
            &["가로눈금자", "세로눈금자", "ruler"],
            g,
        ),
        cmd(
            EditorCommandId::ToggleOutlinePanel,
            "개요 / 목차 패널",
            "Toggle Outline Panel",
            CommandCategory::View,
            &["목차", "toc", "outline"],
            g,
        ),
        cmd(
            EditorCommandId::ToggleFocusMode,
            "집중 모드",
            "Toggle Focus Mode",
            CommandCategory::View,
            &["전체화면", "focus"],
            g,
        ),
        cmd(
            EditorCommandId::ZoomIn,
            "화면 확대",
            "Zoom In",
            CommandCategory::View,
            &["확대", "zoom"],
            g,
        ),
        cmd(
            EditorCommandId::ZoomOut,
            "화면 축소",
            "Zoom Out",
            CommandCategory::View,
            &["축소", "zoom"],
            g,
        ),
        cmd(
            EditorCommandId::ZoomReset,
            "화면 배율 100%",
            "Reset Zoom (100%)",
            CommandCategory::View,
            &["원래크기", "zoom"],
            g,
        ),
        cmd(
            EditorCommandId::ShowDocumentStats,
            "문서 통계",
            "Document Statistics",
            CommandCategory::Tools,
            &["글자수", "원고지", "stats"],
            g,
        ),
    ]
}
