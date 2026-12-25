//! Optical Margin Alignment (Protrusion) Tables & Solver.
//!
//! Allows subtle left/right margin hanging of punctuation, quotes, brackets, hyphens,
//! and optically tapered glyph shapes so that justified left and right text edges appear
//! optically razor-straight across both Latin (`-.,;:'"!?)»`) and CJK/Korean
//! (`「」『』（）【】《》〈〉。、，．`) typography.
//!
//! Protrusion values are stored in deterministic integer milli-em (`1/1000 em`) tables
//! and scaled to CSS px at layout time.

use crate::renderer::typeset::justify::PositionedCluster;
use crate::renderer::typeset::script::ShapedCluster;

/// Side of a line edge where optical protrusion is evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtrusionSide {
    /// Leading (left) edge of a horizontal line.
    Left,
    /// Trailing (right) edge of a horizontal line.
    Right,
}

/// Strength preset for optical margin alignment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ProtrusionPreset {
    /// Optical margin alignment disabled (`0.0em` hang).
    Off,
    /// Conservative optical hang (~65% of standard values).
    Subtle,
    /// Balanced editorial hang modeled on pdfTeX `microtype` + KLREQ/JLREQ defaults.
    #[default]
    Standard,
    /// Strong book/magazine optical hanging (~120% of standard, up to full-width CJK stop hang).
    Editorial,
}

impl ProtrusionPreset {
    /// Default scale multiplier associated with this preset.
    #[inline]
    pub const fn multiplier(self) -> f64 {
        match self {
            Self::Off => 0.0,
            Self::Subtle => 0.65,
            Self::Standard => 1.0,
            Self::Editorial => 1.2,
        }
    }
}

/// Configuration for optical margin protrusion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProtrusionConfig {
    pub preset: ProtrusionPreset,
    /// User-configurable multiplier applied on top of `preset` (clamped to `[0.0, 2.0]`).
    pub scale: f64,
    /// Maximum allowed left-margin hang in em units (clamped to `[0.0, 1.0]`).
    pub max_left_em: f64,
    /// Maximum allowed right-margin hang in em units (clamped to `[0.0, 1.0]`).
    pub max_right_em: f64,
    /// Enable Latin punctuation, hyphens, quotes, and guillemets protrusion.
    pub enable_latin: bool,
    /// Enable CJK/Korean brackets, quotes, commas, and stops protrusion.
    pub enable_cjk: bool,
    /// Enable subtle (`0.05..=0.10em`) optical overhang for tapered Latin letters (`A`, `V`, `W`, `T`, etc.).
    pub enable_optical_letters: bool,
}

impl Default for ProtrusionConfig {
    fn default() -> Self {
        Self::standard()
    }
}

impl ProtrusionConfig {
    /// Balanced standard optical margin alignment for mixed Korean/CJK & Latin text.
    pub const fn standard() -> Self {
        Self {
            preset: ProtrusionPreset::Standard,
            scale: 1.0,
            max_left_em: 0.75,
            max_right_em: 0.85,
            enable_latin: true,
            enable_cjk: true,
            enable_optical_letters: true,
        }
    }

    /// Subtle optical margin alignment suitable for dense technical or legal documents.
    pub const fn subtle() -> Self {
        Self {
            preset: ProtrusionPreset::Subtle,
            scale: 1.0,
            max_left_em: 0.50,
            max_right_em: 0.60,
            enable_latin: true,
            enable_cjk: true,
            enable_optical_letters: false,
        }
    }

    /// Strong editorial book-quality hanging punctuation (up to `1.0em` right hang).
    pub const fn editorial() -> Self {
        Self {
            preset: ProtrusionPreset::Editorial,
            scale: 1.0,
            max_left_em: 0.85,
            max_right_em: 1.0,
            enable_latin: true,
            enable_cjk: true,
            enable_optical_letters: true,
        }
    }

    /// Completely disabled protrusion.
    pub const fn disabled() -> Self {
        Self {
            preset: ProtrusionPreset::Off,
            scale: 0.0,
            max_left_em: 0.0,
            max_right_em: 0.0,
            enable_latin: false,
            enable_cjk: false,
            enable_optical_letters: false,
        }
    }

    /// Effective combined scale multiplier (`preset.multiplier() * scale.clamp(0.0, 2.0)`).
    #[inline]
    pub fn effective_scale(&self) -> f64 {
        self.preset.multiplier() * self.scale.clamp(0.0, 2.0)
    }
}

/// Raw protrusion factors for a single character in em units (`>= 0.0`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ProtrusionFactor {
    /// Left-margin hang in em units.
    pub left_em: f64,
    /// Right-margin hang in em units.
    pub right_em: f64,
}

/// Classification of a protrusion table entry for feature gating.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtrusionCategory {
    LatinPunct,
    LatinLetter,
    CjkPunct,
}

/// Internal milli-em protrusion table entry (`1000 == 1.0 em`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RawProtrusion {
    left_milli_em: u16,
    right_milli_em: u16,
    category: ProtrusionCategory,
}

impl RawProtrusion {
    const fn latin(left: u16, right: u16) -> Self {
        Self {
            left_milli_em: left,
            right_milli_em: right,
            category: ProtrusionCategory::LatinPunct,
        }
    }

    const fn letter(left: u16, right: u16) -> Self {
        Self {
            left_milli_em: left,
            right_milli_em: right,
            category: ProtrusionCategory::LatinLetter,
        }
    }

    const fn cjk(left: u16, right: u16) -> Self {
        Self {
            left_milli_em: left,
            right_milli_em: right,
            category: ProtrusionCategory::CjkPunct,
        }
    }
}

/// Deterministic lookup of raw `(left_milli_em, right_milli_em)` optical protrusion factors.
const fn raw_protrusion_entry(ch: char) -> Option<RawProtrusion> {
    match ch {
        // ---- Latin hyphens, dashes & soft hyphen ----
        '-' | '\u{2010}' | '\u{2011}' | '\u{00AD}' => Some(RawProtrusion::latin(250, 700)),
        '\u{2013}' => Some(RawProtrusion::latin(200, 500)), // en-dash –
        '\u{2014}' => Some(RawProtrusion::latin(150, 350)), // em-dash —

        // ---- Latin stops, commas, colons, semicolons, ellipsis ----
        '.' | ',' => Some(RawProtrusion::latin(0, 700)),
        ';' | ':' => Some(RawProtrusion::latin(0, 500)),
        '\u{2026}' => Some(RawProtrusion::latin(0, 450)), // …

        // ---- Latin quotes, apostrophes & guillemets ----
        '\'' => Some(RawProtrusion::latin(650, 700)),
        '"' => Some(RawProtrusion::latin(550, 600)),
        '\u{2018}' => Some(RawProtrusion::latin(650, 150)), // ‘
        '\u{2019}' => Some(RawProtrusion::latin(150, 700)), // ’
        '\u{201C}' => Some(RawProtrusion::latin(550, 150)), // “
        '\u{201D}' => Some(RawProtrusion::latin(150, 600)), // ”
        '\u{00AB}' => Some(RawProtrusion::latin(450, 100)), // «
        '\u{00BB}' => Some(RawProtrusion::latin(100, 450)), // »
        '\u{2039}' => Some(RawProtrusion::latin(400, 100)), // ‹
        '\u{203A}' => Some(RawProtrusion::latin(100, 400)), // ›

        // ---- Latin exclamation, question & brackets ----
        '!' | '?' => Some(RawProtrusion::latin(0, 220)),
        '\u{00A1}' | '\u{00BF}' => Some(RawProtrusion::latin(220, 0)), // ¡ ¿
        '(' | '[' | '{' => Some(RawProtrusion::latin(250, 0)),
        ')' | ']' | '}' => Some(RawProtrusion::latin(0, 250)),
        '*' | '\u{2022}' => Some(RawProtrusion::latin(200, 200)), // * •

        // ---- Subtle Latin optical letter overhangs (Adobe OMA / microtype) ----
        'A' => Some(RawProtrusion::letter(60, 60)),
        'V' | 'W' | 'Y' => Some(RawProtrusion::letter(70, 70)),
        'T' => Some(RawProtrusion::letter(65, 65)),
        'F' | 'P' => Some(RawProtrusion::letter(0, 60)),
        'L' => Some(RawProtrusion::letter(0, 65)),
        'J' => Some(RawProtrusion::letter(55, 0)),
        'v' | 'w' | 'y' => Some(RawProtrusion::letter(45, 45)),
        'r' | 'f' => Some(RawProtrusion::letter(0, 50)),
        '7' => Some(RawProtrusion::letter(50, 65)),
        '1' => Some(RawProtrusion::letter(50, 0)),

        // ---- CJK / Korean opening brackets (left half of 1em box is built-in whitespace) ----
        '「' | '『' | '（' | '【' | '《' | '〈' | '〔' | '［' | '｛' | '〖' | '〘' | '〚' => {
            Some(RawProtrusion::cjk(500, 0))
        }

        // ---- CJK / Korean closing brackets (right half of 1em box is built-in whitespace) ----
        '」' | '』' | '）' | '】' | '》' | '〉' | '〕' | '］' | '｝' | '〗' | '〙' | '〛' => {
            Some(RawProtrusion::cjk(0, 500))
        }

        // ---- CJK / Korean stops, commas, middle dots & fullwidth punctuation ----
        '。' | '、' | '，' | '．' => Some(RawProtrusion::cjk(0, 600)),
        '：' | '；' => Some(RawProtrusion::cjk(0, 350)),
        '！' | '？' => Some(RawProtrusion::cjk(0, 250)),
        '·' | '・' => Some(RawProtrusion::cjk(250, 250)),

        _ => None,
    }
}

/// Look up scaled and clamped optical protrusion factors (in em units) for `ch`.
#[inline]
pub fn lookup_protrusion(ch: char, config: &ProtrusionConfig) -> ProtrusionFactor {
    let scale = config.effective_scale();
    if scale <= 0.0 {
        return ProtrusionFactor::default();
    }
    let Some(raw) = raw_protrusion_entry(ch) else {
        return ProtrusionFactor::default();
    };
    let enabled = match raw.category {
        ProtrusionCategory::LatinPunct => config.enable_latin,
        ProtrusionCategory::LatinLetter => config.enable_latin && config.enable_optical_letters,
        ProtrusionCategory::CjkPunct => config.enable_cjk,
    };
    if !enabled {
        return ProtrusionFactor::default();
    }
    let max_l = config.max_left_em.clamp(0.0, 1.0);
    let max_r = config.max_right_em.clamp(0.0, 1.0);
    ProtrusionFactor {
        left_em: ((f64::from(raw.left_milli_em) / 1000.0) * scale).clamp(0.0, max_l),
        right_em: ((f64::from(raw.right_milli_em) / 1000.0) * scale).clamp(0.0, max_r),
    }
}

/// Compute the optical hang distance in CSS px for `ch` on `side` at `font_size_px`.
#[inline]
pub fn protrusion_px(
    ch: char,
    side: ProtrusionSide,
    font_size_px: f64,
    config: &ProtrusionConfig,
) -> f64 {
    let fs = font_size_px.max(0.0);
    if fs <= 0.0 {
        return 0.0;
    }
    let factor = lookup_protrusion(ch, config);
    match side {
        ProtrusionSide::Left => factor.left_em * fs,
        ProtrusionSide::Right => factor.right_em * fs,
    }
}

/// Solved left/right optical margin protrusion geometry for a single visual line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineProtrusionSolution {
    /// Leading visible character examined for left hang, if any.
    pub left_char: Option<char>,
    /// Trailing visible character examined for right hang, if any.
    pub right_char: Option<char>,
    /// Distance (px, `>= 0.0`) the first glyph hangs into the left margin.
    pub left_hang_px: f64,
    /// Distance (px, `>= 0.0`) the last glyph hangs into the right margin.
    pub right_hang_px: f64,
    /// Effective line origin X after shifting left (`slot_x - left_hang_px`).
    pub effective_origin_x: f64,
    /// Effective horizontal span available to the line (`available_width_px + left_hang_px + right_hang_px`).
    pub effective_target_width_px: f64,
}

impl LineProtrusionSolution {
    /// Total optical margin extension (`left_hang_px + right_hang_px`).
    #[inline]
    pub fn total_hang_px(&self) -> f64 {
        self.left_hang_px + self.right_hang_px
    }
}

/// Solve optical margin alignment for a line given its leading and trailing visible `(char, font_size_px)`.
pub fn solve_line_protrusion(
    first_glyph: Option<(char, f64)>,
    last_glyph: Option<(char, f64)>,
    slot_x: f64,
    available_width_px: f64,
    config: &ProtrusionConfig,
) -> LineProtrusionSolution {
    let (left_char, left_hang_px) = match first_glyph {
        Some((ch, fs)) => (
            Some(ch),
            protrusion_px(ch, ProtrusionSide::Left, fs, config),
        ),
        None => (None, 0.0),
    };
    let (right_char, right_hang_px) = match last_glyph {
        Some((ch, fs)) => (
            Some(ch),
            protrusion_px(ch, ProtrusionSide::Right, fs, config),
        ),
        None => (None, 0.0),
    };
    let avail = available_width_px.max(0.0);
    LineProtrusionSolution {
        left_char,
        right_char,
        left_hang_px,
        right_hang_px,
        effective_origin_x: slot_x - left_hang_px,
        effective_target_width_px: avail + left_hang_px + right_hang_px,
    }
}

/// Solve optical margin alignment directly over a line's [`ShapedCluster`] slice,
/// automatically skipping leading/trailing whitespace, tabs, soft hyphens, and hard line breaks.
pub fn solve_clusters_protrusion(
    clusters: &[ShapedCluster],
    slot_x: f64,
    available_width_px: f64,
    config: &ProtrusionConfig,
) -> LineProtrusionSolution {
    let is_visible = |c: &ShapedCluster| -> bool {
        !c.is_whitespace() && !c.is_tab() && !c.is_hard_break() && !c.is_soft_hyphen()
    };

    let first_glyph = clusters
        .iter()
        .find(|c| is_visible(c))
        .and_then(|c| c.primary_char().map(|ch| (ch, c.style.effective_size_px)));

    let last_glyph = clusters.iter().rev().find(|c| is_visible(c)).and_then(|c| {
        c.text
            .chars()
            .last()
            .map(|ch| (ch, c.style.effective_size_px))
    });

    solve_line_protrusion(first_glyph, last_glyph, slot_x, available_width_px, config)
}

/// Shift already-positioned clusters horizontally by `-solution.left_hang_px` so the leading
/// glyph optically hangs into the left margin.
pub fn apply_protrusion_to_positions(
    positions: &mut [PositionedCluster],
    solution: &LineProtrusionSolution,
) {
    if solution.left_hang_px.abs() <= 1e-9 {
        return;
    }
    for pos in positions {
        pos.x -= solution.left_hang_px;
    }
}
