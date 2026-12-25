//! Lightweight UAX #9 Bidirectional (BiDi) Run Resolver & Neutral Mirroring (Spec §1.6).
//!
//! Resolves embedding levels for mixed LTR/RTL paragraphs (Arabic, Hebrew, Syriac, Thaana,
//! Latin, Hangul, CJK, numbers, and neutral punctuation), reorders visual runs left-to-right
//! while preserving logical character ranges for `TextSourceTable`, and mirrors paired
//! punctuation in RTL runs.

use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Base paragraph direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BidiDirection {
    #[default]
    Ltr,
    Rtl,
}

/// Subset of UAX #9 Bidirectional Character Classes needed for document typesetting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BidiClass {
    /// Left-to-Right (Latin, Hangul, CJK, Kana, Greek, Cyrillic, etc.)
    L,
    /// Right-to-Left (Hebrew, etc.)
    R,
    /// Right-to-Left Arabic
    Al,
    /// European Number (`0-9`)
    En,
    /// European Number Separator (`+`, `-`)
    Es,
    /// European Number Terminator (`$`, `%`, `₩`, etc.)
    Et,
    /// Arabic-Indic Number
    An,
    /// Common Number Separator (`,`, `.`, `:`)
    Cs,
    /// Non-Spacing Mark
    Nsm,
    /// Boundary Neutral / Format control
    Bn,
    /// Whitespace
    Ws,
    /// Other Neutrals (brackets, quotes, punctuation, symbols)
    On,
    /// Explicit directional overrides/embeddings/isolates
    Lre,
    Rle,
    Lro,
    Rlo,
    Pdf,
    Lri,
    Rli,
    Fsi,
    Pdi,
}

/// Classify a Unicode scalar value into its UAX #9 BiDi class.
pub fn classify_bidi_char(ch: char) -> BidiClass {
    let cp = ch as u32;
    match cp {
        0x202A => BidiClass::Lre,
        0x202B => BidiClass::Rle,
        0x202C => BidiClass::Pdf,
        0x202D => BidiClass::Lro,
        0x202E => BidiClass::Rlo,
        0x2066 => BidiClass::Lri,
        0x2067 => BidiClass::Rli,
        0x2068 => BidiClass::Fsi,
        0x2069 => BidiClass::Pdi,
        0x200E => BidiClass::L,  // LRM
        0x200F => BidiClass::R,  // RLM
        0x061C => BidiClass::Al, // ALM
        // Hebrew block & Alphabetic Presentation Forms (Hebrew)
        0x0590..=0x05FF | 0xFB1D..=0xFB4F => {
            if matches!(cp, 0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7) {
                BidiClass::Nsm
            } else {
                BidiClass::R
            }
        }
        // Arabic, Syriac, Thaana, Arabic Presentation Forms A & B
        0x0600..=0x06FF | 0x0700..=0x07BF | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            if matches!(cp, 0x0660..=0x0669 | 0x066B..=0x066C) {
                BidiClass::An
            } else if matches!(cp, 0x06F0..=0x06F9) {
                BidiClass::En
            } else if matches!(
                cp,
                0x0610..=0x061A
                    | 0x064B..=0x065F
                    | 0x0670
                    | 0x06D6..=0x06DC
                    | 0x06DF..=0x06E4
                    | 0x06E7..=0x06E8
                    | 0x06EA..=0x06ED
            ) {
                BidiClass::Nsm
            } else {
                BidiClass::Al
            }
        }
        // ASCII digits
        0x0030..=0x0039 => BidiClass::En,
        // European separators
        0x002B | 0x002D => BidiClass::Es,
        // European terminators
        0x0023..=0x0025 | 0x00A2..=0x00A5 | 0x20A0..=0x20CF => BidiClass::Et,
        // Common separators
        0x002C | 0x002E | 0x002F | 0x003A => BidiClass::Cs,
        // Whitespace
        0x0009 | 0x000C | 0x0020 | 0x00A0 | 0x2000..=0x200A | 0x3000 => BidiClass::Ws,
        // Boundary neutrals / zero-width controls
        0x0000..=0x0008 | 0x000E..=0x001F | 0x007F | 0x00AD | 0x200B..=0x200D => BidiClass::Bn,
        // Combining marks
        0x0300..=0x036F | 0xFE00..=0xFE0F => BidiClass::Nsm,
        // Neutral ASCII & general punctuation/brackets
        0x0021..=0x0022
        | 0x0026..=0x002A
        | 0x003B..=0x0040
        | 0x005B..=0x0060
        | 0x007B..=0x007E
        | 0x00AB
        | 0x00BB
        | 0x2010..=0x2027
        | 0x2030..=0x205E
        | 0x3001..=0x301F
        | 0xFF01..=0xFF0F
        | 0xFF1A..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65 => BidiClass::On,
        _ => BidiClass::L,
    }
}

/// Mirror paired bracket/delimiter glyphs in RTL runs per UAX #9 Rule L4.
pub fn bidi_mirror_char(ch: char) -> char {
    match ch {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        '‹' => '›',
        '›' => '‹',
        '（' => '）',
        '）' => '（',
        '［' => '］',
        '］' => '［',
        '｛' => '｝',
        '｝' => '｛',
        '〈' => '〉',
        '〉' => '〈',
        '《' => '》',
        '》' => '《',
        '「' => '」',
        '」' => '「',
        '『' => '』',
        '』' => '『',
        '【' => '】',
        '】' => '【',
        '〔' => '〕',
        '〕' => '〔',
        _ => ch,
    }
}

/// Returns `true` if the text contains any RTL characters or explicit RTL controls.
pub fn contains_rtl(text: &str) -> bool {
    text.chars().any(|ch| {
        matches!(
            classify_bidi_char(ch),
            BidiClass::R | BidiClass::Al | BidiClass::Rle | BidiClass::Rlo | BidiClass::Rli
        )
    })
}

/// Detect base paragraph direction via UAX #9 rules P2/P3 (first strong character).
pub fn detect_base_direction(text: &str) -> BidiDirection {
    for ch in text.chars() {
        match classify_bidi_char(ch) {
            BidiClass::L => return BidiDirection::Ltr,
            BidiClass::R | BidiClass::Al => return BidiDirection::Rtl,
            _ => {}
        }
    }
    BidiDirection::Ltr
}

/// A resolved contiguous visual BiDi run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiRun {
    /// Logical character index range `[start..end)` in the original input string.
    pub logical_range: Range<usize>,
    /// Resolved UAX #9 embedding level (even = LTR, odd = RTL).
    pub level: u8,
    /// Convenience flag (`level % 2 == 1`).
    pub is_rtl: bool,
    /// Visual-order text for rendering (reversed and bracket-mirrored when `is_rtl`).
    pub visual_text: String,
}

/// Full BiDi resolution output for a single line or paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBidiLine {
    pub base_direction: BidiDirection,
    /// Per-logical-char resolved embedding levels.
    pub levels: Vec<u8>,
    /// Visual runs ordered strictly left-to-right for painting.
    pub visual_runs: Vec<BidiRun>,
}

/// Resolve UAX #9 embedding levels and left-to-right visual runs for `text`.
/// If `explicit_base` is `None`, auto-detects base direction via P2/P3.
pub fn resolve_bidi_runs(text: &str, explicit_base: Option<BidiDirection>) -> ResolvedBidiLine {
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    let base_direction = explicit_base.unwrap_or_else(|| detect_base_direction(text));
    if n == 0 {
        return ResolvedBidiLine {
            base_direction,
            levels: Vec::new(),
            visual_runs: Vec::new(),
        };
    }

    // Fast path: pure LTR paragraph with no RTL chars or explicit overrides
    if base_direction == BidiDirection::Ltr && !contains_rtl(text) {
        return ResolvedBidiLine {
            base_direction,
            levels: vec![0; n],
            visual_runs: vec![BidiRun {
                logical_range: 0..n,
                level: 0,
                is_rtl: false,
                visual_text: text.to_string(),
            }],
        };
    }

    let base_level: u8 = match base_direction {
        BidiDirection::Ltr => 0,
        BidiDirection::Rtl => 1,
    };

    // Step 1: Initial classification and explicit embedding/override stack (X1-X8)
    let mut classes: Vec<BidiClass> = chars.iter().map(|&c| classify_bidi_char(c)).collect();
    let mut levels = vec![base_level; n];
    // Stack entries: (embedding_level, directional_override: Option<BidiClass>)
    let mut stack: Vec<(u8, Option<BidiClass>)> = vec![(base_level, None)];

    for i in 0..n {
        let (cur_lvl, cur_ovr) = *stack.last().unwrap_or(&(base_level, None));
        match classes[i] {
            BidiClass::Lre => {
                let next = next_even_level(cur_lvl);
                if next <= 125 {
                    stack.push((next, None));
                }
                levels[i] = cur_lvl;
                classes[i] = BidiClass::Bn;
            }
            BidiClass::Rle => {
                let next = next_odd_level(cur_lvl);
                if next <= 125 {
                    stack.push((next, None));
                }
                levels[i] = cur_lvl;
                classes[i] = BidiClass::Bn;
            }
            BidiClass::Lro => {
                let next = next_even_level(cur_lvl);
                if next <= 125 {
                    stack.push((next, Some(BidiClass::L)));
                }
                levels[i] = cur_lvl;
                classes[i] = BidiClass::Bn;
            }
            BidiClass::Rlo => {
                let next = next_odd_level(cur_lvl);
                if next <= 125 {
                    stack.push((next, Some(BidiClass::R)));
                }
                levels[i] = cur_lvl;
                classes[i] = BidiClass::Bn;
            }
            BidiClass::Lri => {
                let next = next_even_level(cur_lvl);
                if next <= 125 {
                    stack.push((next, None));
                }
                levels[i] = cur_lvl;
                classes[i] = BidiClass::On;
            }
            BidiClass::Rli => {
                let next = next_odd_level(cur_lvl);
                if next <= 125 {
                    stack.push((next, None));
                }
                levels[i] = cur_lvl;
                classes[i] = BidiClass::On;
            }
            BidiClass::Fsi => {
                let slice_dir = detect_base_direction(&chars[i + 1..].iter().collect::<String>());
                let next = match slice_dir {
                    BidiDirection::Ltr => next_even_level(cur_lvl),
                    BidiDirection::Rtl => next_odd_level(cur_lvl),
                };
                if next <= 125 {
                    stack.push((next, None));
                }
                levels[i] = cur_lvl;
                classes[i] = BidiClass::On;
            }
            BidiClass::Pdf | BidiClass::Pdi => {
                if stack.len() > 1 {
                    stack.pop();
                }
                levels[i] = stack.last().map_or(base_level, |s| s.0);
                classes[i] = BidiClass::Bn;
            }
            _ => {
                levels[i] = cur_lvl;
                if let Some(ovr) = cur_ovr {
                    classes[i] = ovr;
                }
            }
        }
    }

    let sos = if base_level % 2 == 1 {
        BidiClass::R
    } else {
        BidiClass::L
    };
    let eos = sos;

    // Step 2: Weak type resolution (W1..W7)
    // W1: NSM takes previous char's type (or sos)
    for i in 0..n {
        if classes[i] == BidiClass::Nsm {
            classes[i] = if i == 0 { sos } else { classes[i - 1] };
        }
    }
    // W2: EN -> AN when preceded by strong AL
    let mut last_strong = sos;
    for cls in &mut classes {
        match *cls {
            BidiClass::L | BidiClass::R | BidiClass::Al => last_strong = *cls,
            BidiClass::En if last_strong == BidiClass::Al => *cls = BidiClass::An,
            _ => {}
        }
    }
    // W3: AL -> R
    for cls in &mut classes {
        if *cls == BidiClass::Al {
            *cls = BidiClass::R;
        }
    }
    // W4: Single ES between EN, or CS between matching EN/AN
    for i in 1..n.saturating_sub(1) {
        if classes[i] == BidiClass::Es
            && classes[i - 1] == BidiClass::En
            && classes[i + 1] == BidiClass::En
        {
            classes[i] = BidiClass::En;
        } else if classes[i] == BidiClass::Cs {
            if classes[i - 1] == BidiClass::En && classes[i + 1] == BidiClass::En {
                classes[i] = BidiClass::En;
            } else if classes[i - 1] == BidiClass::An && classes[i + 1] == BidiClass::An {
                classes[i] = BidiClass::An;
            }
        }
    }
    // W5: ET adjacent to EN becomes EN
    for i in 0..n {
        if classes[i] == BidiClass::Et {
            let left_en = i > 0 && classes[i - 1] == BidiClass::En;
            let right_en = classes[i + 1..]
                .iter()
                .find(|&&c| c != BidiClass::Et)
                .is_some_and(|&c| c == BidiClass::En);
            if left_en || right_en {
                classes[i] = BidiClass::En;
            }
        }
    }
    // W6: Remaining ES/ET/CS become ON
    for cls in &mut classes {
        if matches!(*cls, BidiClass::Es | BidiClass::Et | BidiClass::Cs) {
            *cls = BidiClass::On;
        }
    }
    // W7: EN after strong L becomes L
    let mut prev_strong = sos;
    for cls in &mut classes {
        match *cls {
            BidiClass::L | BidiClass::R => prev_strong = *cls,
            BidiClass::En if prev_strong == BidiClass::L => *cls = BidiClass::L,
            _ => {}
        }
    }

    // Step 3: Neutral type resolution (N0 Paired Brackets, then N1..N2)
    resolve_paired_brackets_n0(&chars, &mut classes, &levels, sos);

    let mut i = 0;
    while i < n {
        if is_neutral(classes[i]) {
            let start = i;
            while i < n && is_neutral(classes[i]) {
                i += 1;
            }
            let left_dir = if start == 0 {
                sos
            } else {
                strong_for_neutral(classes[start - 1])
            };
            let right_dir = if i >= n {
                eos
            } else {
                strong_for_neutral(classes[i])
            };
            let resolved_cls = if left_dir == right_dir {
                left_dir
            } else {
                let lvl = levels[start];
                if lvl % 2 == 1 {
                    BidiClass::R
                } else {
                    BidiClass::L
                }
            };
            for cls in &mut classes[start..i] {
                *cls = resolved_cls;
            }
        } else {
            i += 1;
        }
    }

    // Step 4: Implicit level resolution (I1..I2)
    for idx in 0..n {
        let lvl = levels[idx];
        if lvl.is_multiple_of(2) {
            match classes[idx] {
                BidiClass::R => levels[idx] = lvl.saturating_add(1),
                BidiClass::An | BidiClass::En => levels[idx] = lvl.saturating_add(2),
                _ => {}
            }
        } else {
            match classes[idx] {
                BidiClass::L | BidiClass::En | BidiClass::An => {
                    levels[idx] = lvl.saturating_add(1);
                }
                _ => {}
            }
        }
    }

    // Rule L1: Reset trailing whitespace to paragraph embedding level
    let mut k = n;
    while k > 0 && classify_bidi_char(chars[k - 1]) == BidiClass::Ws {
        k -= 1;
        levels[k] = base_level;
    }

    // Group contiguous logical runs sharing the same resolved level
    let mut runs: Vec<(Range<usize>, u8)> = Vec::new();
    let mut run_start = 0usize;
    for idx in 1..=n {
        if idx == n || levels[idx] != levels[run_start] {
            runs.push((run_start..idx, levels[run_start]));
            run_start = idx;
        }
    }

    // Rule L2: Reverse contiguous sequences of runs at level >= L, from max_level down to min_odd_level
    let max_level = runs.iter().map(|r| r.1).max().unwrap_or(0);
    let min_odd = runs
        .iter()
        .map(|r| r.1)
        .filter(|&l| l % 2 == 1)
        .min()
        .unwrap_or(max_level.saturating_add(1));

    if min_odd <= max_level {
        for lvl in (min_odd..=max_level).rev() {
            let mut r_idx = 0;
            while r_idx < runs.len() {
                if runs[r_idx].1 >= lvl {
                    let seg_start = r_idx;
                    while r_idx < runs.len() && runs[r_idx].1 >= lvl {
                        r_idx += 1;
                    }
                    runs[seg_start..r_idx].reverse();
                } else {
                    r_idx += 1;
                }
            }
        }
    }

    // Build final BidiRun structs (filtering explicit format controls and mirroring RTL punctuation)
    let visual_runs = runs
        .into_iter()
        .map(|(range, level)| {
            let is_rtl = level % 2 == 1;
            let visual_text: String = if is_rtl {
                chars[range.clone()]
                    .iter()
                    .rev()
                    .copied()
                    .filter(|&c| !is_bidi_format_control(c))
                    .map(bidi_mirror_char)
                    .collect()
            } else {
                chars[range.clone()]
                    .iter()
                    .copied()
                    .filter(|&c| !is_bidi_format_control(c))
                    .collect()
            };
            BidiRun {
                logical_range: range,
                level,
                is_rtl,
                visual_text,
            }
        })
        .collect();

    ResolvedBidiLine {
        base_direction,
        levels,
        visual_runs,
    }
}

#[inline]
fn next_even_level(lvl: u8) -> u8 {
    if lvl.is_multiple_of(2) {
        lvl.saturating_add(2)
    } else {
        lvl.saturating_add(1)
    }
}

#[inline]
fn next_odd_level(lvl: u8) -> u8 {
    if lvl % 2 == 1 {
        lvl.saturating_add(2)
    } else {
        lvl.saturating_add(1)
    }
}

#[inline]
fn is_neutral(cls: BidiClass) -> bool {
    matches!(cls, BidiClass::Ws | BidiClass::On | BidiClass::Bn)
}

#[inline]
fn strong_for_neutral(cls: BidiClass) -> BidiClass {
    match cls {
        BidiClass::L => BidiClass::L,
        BidiClass::R | BidiClass::Al | BidiClass::En | BidiClass::An => BidiClass::R,
        _ => BidiClass::L,
    }
}

#[inline]
fn is_bidi_format_control(ch: char) -> bool {
    matches!(
        ch as u32,
        0x200E..=0x200F | 0x061C | 0x202A..=0x202E | 0x2066..=0x2069
    )
}

fn closing_bracket_for(ch: char) -> Option<char> {
    match ch {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '<' => Some('>'),
        '«' => Some('»'),
        '‹' => Some('›'),
        '（' => Some('）'),
        '［' => Some('］'),
        '｛' => Some('｝'),
        '〈' => Some('〉'),
        '《' => Some('》'),
        '「' => Some('」'),
        '『' => Some('』'),
        '【' => Some('】'),
        '〔' => Some('〕'),
        _ => None,
    }
}

fn is_closing_bracket(ch: char) -> bool {
    matches!(
        ch,
        ')' | ']'
            | '}'
            | '>'
            | '»'
            | '›'
            | '）'
            | '］'
            | '｝'
            | '〉'
            | '》'
            | '」'
            | '』'
            | '】'
            | '〕'
    )
}

/// UAX #9 Rule N0: Paired Bracket Algorithm (BD16 + N0).
fn resolve_paired_brackets_n0(
    chars: &[char],
    classes: &mut [BidiClass],
    levels: &[u8],
    sos: BidiClass,
) {
    let mut stack: Vec<(usize, char)> = Vec::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();

    for (idx, &ch) in chars.iter().enumerate() {
        if classes[idx] != BidiClass::On {
            continue;
        }
        if let Some(expected_close) = closing_bracket_for(ch) {
            if stack.len() >= 63 {
                break;
            }
            stack.push((idx, expected_close));
        } else if is_closing_bracket(ch)
            && let Some(pos) = stack.iter().rposition(|&(_, exp)| exp == ch)
        {
            let (open_idx, _) = stack[pos];
            stack.truncate(pos);
            pairs.push((open_idx, idx));
        }
    }

    pairs.sort_by_key(|&(open_idx, _)| open_idx);

    for (open_idx, close_idx) in pairs {
        let embed_dir = if levels[open_idx] % 2 == 1 {
            BidiClass::R
        } else {
            BidiClass::L
        };
        let opp_dir = if embed_dir == BidiClass::L {
            BidiClass::R
        } else {
            BidiClass::L
        };

        let mut found_embed = false;
        let mut found_opp = false;
        for &cls in &classes[(open_idx + 1)..close_idx] {
            if matches!(
                cls,
                BidiClass::L | BidiClass::R | BidiClass::En | BidiClass::An
            ) {
                let s = strong_for_neutral(cls);
                if s == embed_dir {
                    found_embed = true;
                    break;
                } else if s == opp_dir {
                    found_opp = true;
                }
            }
        }

        if found_embed {
            classes[open_idx] = embed_dir;
            classes[close_idx] = embed_dir;
        } else if found_opp {
            let ctx_dir = classes[..open_idx]
                .iter()
                .rev()
                .find(|&&c| {
                    matches!(
                        c,
                        BidiClass::L | BidiClass::R | BidiClass::En | BidiClass::An
                    )
                })
                .map(|&c| strong_for_neutral(c))
                .unwrap_or(sos);
            let target = if ctx_dir == opp_dir {
                opp_dir
            } else {
                embed_dir
            };
            classes[open_idx] = target;
            classes[close_idx] = target;
        }
    }
}
