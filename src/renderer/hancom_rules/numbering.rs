//! Complete Hancom 10-Level Cascading Outline, List Numbering & Bullet Layout Engine.
//!
//! Implements:
//! - All 19 canonical Hancom [`NumberFormat`] scripts (`0..=18`) with full multi-digit
//!   Sino-Korean (`일이삼..구천구백구십구`) and Hanja (`一二三..九千九百九十九`) support.
//! - Extended Hancom Korean/CJK scripts (`하나둘셋` native Korean numerals, parenthesized
//!   `괄호문자` digits/Latin/Hangul Jamo/Hangul Syllables/Hanja, circled `원문자`).
//! - 10-level cascading outline & list counter engine with `^1.^2.^3.`..`^10.` template
//!   interpolation, automatic sub-level restart on higher-level transitions, and explicit
//!   `NumberingRestart::NewStart` / per-level start overrides.
//! - Exact hanging-indent marker positioning (`NumberingAlign`, `TextOffsetType::Percent`
//!   vs `HwpUnit`, `use_inst_width`, `width_adjust`, `auto_indent` collision avoidance).
//! - Text, checkable (`☐`/`☑`), and embedded image bullet alignment.

use crate::model::{
    HeadingKind, ImageFill, NumberFormat, NumberingAlign, NumberingLevel, NumberingRestart,
    ParaShape, RichBulletDef, RichNumberingDef, TextOffsetType,
};
use crate::units::{HwpUnit, RectPx};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum outline/list nesting depth supported by Hancom HWP/HWPX (levels 1..=10).
pub const MAX_NUMBERING_LEVELS: usize = 10;

/// Extended Hancom numbering script covering all 19 [`NumberFormat`] variants plus
/// native Korean (`하나둘셋`) and parenthesized (`괄호문자`) scripts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum HancomNumberScript {
    /// Standard Hancom 19-variant `NumberFormat`.
    #[default]
    Digit,
    CircledDigit,
    UpperRoman,
    LowerRoman,
    UpperAlpha,
    LowerAlpha,
    CircledUpperAlpha,
    CircledLowerAlpha,
    /// `가, 나, 다, ..., 하`
    HangulSyllable,
    /// `㉮, ㉯, ㉰, ..., ㉻`
    CircledHangulSyllable,
    /// `ㄱ, ㄴ, ㄷ, ..., ㅎ`
    HangulJamo,
    /// `㉠, ㉡, ㉢, ..., ㉭`
    CircledHangulJamo,
    /// Sino-Korean `일, 이, 삼, ..., 십, 십일, 이십삼, ...`
    HangulDigit,
    /// Hanja `一, 二, 三, ..., 十, 十一, 二十三, ...`
    HanjaDigit,
    /// Circled Hanja `㊀, ㊁, ㊂, ..., ㊉`
    CircledHanjaDigit,
    /// Ten Heavenly Stems in Hangul `갑, 을, 병, 정, 무, 기, 경, 신, 임, 계`
    HanjaGapEul,
    /// Ten Heavenly Stems in Hanja `甲, 乙, 丙, 丁, 戊, 己, 庚, 辛, 壬, 癸`
    HanjaGapEulHanja,
    /// Cycling four-symbol `※, ☆, ★, ○`
    FourSymbol,
    /// Repeating user character (e.g. `*`, `**`, `***`)
    UserChar,
    /// Native Korean ordinal/cardinal numerals `하나, 둘, 셋, ..., 열, 열하나, 스물, ...`
    NativeKorean,
    /// Parenthesized digits `⑴..⒇` (`U+2474..=U+2487`, fallback `(n)`)
    ParenDigit,
    /// Parenthesized lowercase Latin `⒜..⒵` (`U+249C..=U+24B5`)
    ParenLowerAlpha,
    /// Parenthesized Hangul Jamo `㈀..㈍` (`U+3200..=U+320D`)
    ParenHangulJamo,
    /// Parenthesized Hangul Syllables `㈎..㈛` (`U+320E..=U+321B`)
    ParenHangulSyllable,
    /// Parenthesized Hanja digits `㈠..㈩` (`U+3220..=U+3229`)
    ParenHanjaDigit,
}

impl From<NumberFormat> for HancomNumberScript {
    fn from(fmt: NumberFormat) -> Self {
        match fmt {
            NumberFormat::Digit => Self::Digit,
            NumberFormat::CircledDigit => Self::CircledDigit,
            NumberFormat::UpperRoman => Self::UpperRoman,
            NumberFormat::LowerRoman => Self::LowerRoman,
            NumberFormat::UpperAlpha => Self::UpperAlpha,
            NumberFormat::LowerAlpha => Self::LowerAlpha,
            NumberFormat::CircledUpperAlpha => Self::CircledUpperAlpha,
            NumberFormat::CircledLowerAlpha => Self::CircledLowerAlpha,
            NumberFormat::HangulSyllable => Self::HangulSyllable,
            NumberFormat::CircledHangulSyllable => Self::CircledHangulSyllable,
            NumberFormat::HangulJamo => Self::HangulJamo,
            NumberFormat::CircledHangulJamo => Self::CircledHangulJamo,
            NumberFormat::HangulDigit => Self::HangulDigit,
            NumberFormat::HanjaDigit => Self::HanjaDigit,
            NumberFormat::CircledHanjaDigit => Self::CircledHanjaDigit,
            NumberFormat::HanjaGapEul => Self::HanjaGapEul,
            NumberFormat::HanjaGapEulHanja => Self::HanjaGapEulHanja,
            NumberFormat::FourSymbol => Self::FourSymbol,
            NumberFormat::UserChar => Self::UserChar,
        }
    }
}

/// Format a 1-based counter `n` using any canonical Hancom [`NumberFormat`] with full
/// multi-digit Sino-Korean (`일이삼`) and Hanja (`一二三`) support.
pub fn format_hancom_number(format: NumberFormat, n: u32, user_char: Option<char>) -> String {
    format_script_number(HancomNumberScript::from(format), n, user_char)
}

/// Format a 1-based counter `n` using any [`HancomNumberScript`].
pub fn format_script_number(script: HancomNumberScript, n: u32, user_char: Option<char>) -> String {
    if n == 0 {
        return match script {
            HancomNumberScript::HangulDigit | HancomNumberScript::NativeKorean => "영".to_string(),
            HancomNumberScript::HanjaDigit => "零".to_string(),
            _ => "0".to_string(),
        };
    }

    let idx = (n - 1) as usize;
    match script {
        HancomNumberScript::Digit => n.to_string(),
        HancomNumberScript::CircledDigit => format_circled_digit(n),
        HancomNumberScript::UpperRoman => format_roman(n, true),
        HancomNumberScript::LowerRoman => format_roman(n, false),
        HancomNumberScript::UpperAlpha => format_alpha(idx, true),
        HancomNumberScript::LowerAlpha => format_alpha(idx, false),
        HancomNumberScript::CircledUpperAlpha => {
            if n <= 26 {
                char::from_u32(0x24B6 + (n - 1))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| format_alpha(idx, true))
            } else {
                format!("({})", format_alpha(idx, true))
            }
        }
        HancomNumberScript::CircledLowerAlpha => {
            if n <= 26 {
                char::from_u32(0x24D0 + (n - 1))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| format_alpha(idx, false))
            } else {
                format!("({})", format_alpha(idx, false))
            }
        }
        HancomNumberScript::HangulSyllable => {
            const GANADA: [char; 14] = [
                '가', '나', '다', '라', '마', '바', '사', '아', '자', '차', '카', '타', '파', '하',
            ];
            GANADA[idx % GANADA.len()].to_string()
        }
        HancomNumberScript::CircledHangulSyllable => char::from_u32(0x326E + (idx % 14) as u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| "㉮".to_string()),
        HancomNumberScript::HangulJamo => {
            const JAMO: [char; 14] = [
                'ㄱ', 'ㄴ', 'ㄷ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅅ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ',
            ];
            JAMO[idx % JAMO.len()].to_string()
        }
        HancomNumberScript::CircledHangulJamo => char::from_u32(0x3260 + (idx % 14) as u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| "㉠".to_string()),
        HancomNumberScript::HangulDigit => format_sino_korean(n),
        HancomNumberScript::HanjaDigit => format_hanja_number(n),
        HancomNumberScript::CircledHanjaDigit => {
            if n <= 10 {
                char::from_u32(0x3280 + (n - 1))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| format_hanja_number(n))
            } else {
                format!("({})", format_hanja_number(n))
            }
        }
        HancomNumberScript::HanjaGapEul => {
            const STEMS: [char; 10] = ['갑', '을', '병', '정', '무', '기', '경', '신', '임', '계'];
            STEMS[idx % STEMS.len()].to_string()
        }
        HancomNumberScript::HanjaGapEulHanja => {
            const STEMS: [char; 10] = ['甲', '乙', '丙', '丁', '戊', '己', '庚', '辛', '壬', '癸'];
            STEMS[idx % STEMS.len()].to_string()
        }
        HancomNumberScript::FourSymbol => {
            const SYMS: [char; 4] = ['※', '☆', '★', '○'];
            let sym = SYMS[idx % SYMS.len()];
            let repeat = (idx / SYMS.len()) + 1;
            std::iter::repeat_n(sym, repeat.min(8)).collect()
        }
        HancomNumberScript::UserChar => {
            let ch = user_char.unwrap_or('*');
            let repeat = (n as usize).clamp(1, 16);
            std::iter::repeat_n(ch, repeat).collect()
        }
        HancomNumberScript::NativeKorean => format_native_korean(n),
        HancomNumberScript::ParenDigit => match n {
            1..=20 => char::from_u32(0x2474 + (n - 1))
                .map(|c| c.to_string())
                .unwrap_or_else(|| format!("({n})")),
            _ => format!("({n})"),
        },
        HancomNumberScript::ParenLowerAlpha => {
            if n <= 26 {
                char::from_u32(0x249C + (n - 1))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| format!("({})", format_alpha(idx, false)))
            } else {
                format!("({})", format_alpha(idx, false))
            }
        }
        HancomNumberScript::ParenHangulJamo => char::from_u32(0x3200 + (idx % 14) as u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| "(ㄱ)".to_string()),
        HancomNumberScript::ParenHangulSyllable => char::from_u32(0x320E + (idx % 14) as u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| "(가)".to_string()),
        HancomNumberScript::ParenHanjaDigit => {
            if n <= 10 {
                char::from_u32(0x3220 + (n - 1))
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| format!("({})", format_hanja_number(n)))
            } else {
                format!("({})", format_hanja_number(n))
            }
        }
    }
}

fn format_circled_digit(n: u32) -> String {
    match n {
        1..=20 => char::from_u32(0x2460 + (n - 1))
            .map(|c| c.to_string())
            .unwrap_or_else(|| n.to_string()),
        21..=35 => char::from_u32(0x3251 + (n - 21))
            .map(|c| c.to_string())
            .unwrap_or_else(|| n.to_string()),
        36..=50 => char::from_u32(0x32B1 + (n - 36))
            .map(|c| c.to_string())
            .unwrap_or_else(|| n.to_string()),
        _ => format!("({n})"),
    }
}

fn format_alpha(idx: usize, upper: bool) -> String {
    let base = if upper { b'A' } else { b'a' };
    let letter = char::from(base + (idx % 26) as u8);
    let repeat = (idx / 26) + 1;
    std::iter::repeat_n(letter, repeat.min(8)).collect()
}

fn format_roman(mut n: u32, upper: bool) -> String {
    if n == 0 || n >= 4000 {
        return n.to_string();
    }
    const TABLE: [(u32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    let mut out = String::new();
    for &(val, sym) in &TABLE {
        while n >= val {
            out.push_str(sym);
            n -= val;
        }
    }
    if upper { out } else { out.to_ascii_lowercase() }
}

/// Format Sino-Korean numerals (`일, 이, 삼, ..., 십, 십일, 이십삼, 백, 천, 만`).
pub fn format_sino_korean(n: u32) -> String {
    if n == 0 {
        return "영".to_string();
    }
    if n >= 100_000 {
        return n.to_string();
    }
    const DIGITS: [&str; 10] = ["", "일", "이", "삼", "사", "오", "육", "칠", "팔", "구"];
    const UNITS: [(u32, &str); 4] = [(10_000, "만"), (1_000, "천"), (100, "백"), (10, "십")];

    let mut rem = n;
    let mut out = String::new();
    for &(unit_val, unit_str) in &UNITS {
        let d = (rem / unit_val) as usize;
        rem %= unit_val;
        if d > 0 {
            if d > 1 {
                out.push_str(DIGITS[d]);
            }
            out.push_str(unit_str);
        }
    }
    if rem > 0 {
        out.push_str(DIGITS[rem as usize]);
    }
    out
}

/// Format Hanja numerals (`一, 二, 三, ..., 十, 十一, 二十三, 百, 千, 萬`).
pub fn format_hanja_number(n: u32) -> String {
    if n == 0 {
        return "零".to_string();
    }
    if n >= 100_000 {
        return n.to_string();
    }
    const DIGITS: [&str; 10] = ["", "一", "二", "三", "四", "五", "六", "七", "八", "九"];
    const UNITS: [(u32, &str); 4] = [(10_000, "萬"), (1_000, "千"), (100, "百"), (10, "十")];

    let mut rem = n;
    let mut out = String::new();
    for &(unit_val, unit_str) in &UNITS {
        let d = (rem / unit_val) as usize;
        rem %= unit_val;
        if d > 0 {
            if d > 1 {
                out.push_str(DIGITS[d]);
            }
            out.push_str(unit_str);
        }
    }
    if rem > 0 {
        out.push_str(DIGITS[rem as usize]);
    }
    out
}

/// Format Native Korean numerals (`하나, 둘, 셋, ..., 열, 열하나, 스물, 스물둘, ..., 아흔아홉, 백`).
pub fn format_native_korean(n: u32) -> String {
    if n == 0 {
        return "영".to_string();
    }
    if n == 100 {
        return "백".to_string();
    }
    if n > 100 {
        return format_sino_korean(n);
    }
    const ONES: [&str; 10] = [
        "", "하나", "둘", "셋", "넷", "다섯", "여섯", "일곱", "여덟", "아홉",
    ];
    const TENS: [&str; 10] = [
        "", "열", "스물", "서른", "마흔", "쉰", "예순", "일흔", "여든", "아흔",
    ];
    let tens = (n / 10) as usize;
    let ones = (n % 10) as usize;
    let mut out = String::new();
    out.push_str(TENS[tens]);
    out.push_str(ONES[ones]);
    out
}

/// Interpolate a Hancom numbering template string (`"^1.^2.^3."`, `"(^5)"`, `"제^1장"`, `"^10."`)
/// using active 10-level counters and per-level scripts.
///
/// Supports `^^` to emit a literal `^` character.
pub fn interpolate_template(
    template: &str,
    counters: &[u32; MAX_NUMBERING_LEVELS],
    scripts: &[HancomNumberScript; MAX_NUMBERING_LEVELS],
    user_chars: &[Option<char>; MAX_NUMBERING_LEVELS],
) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::with_capacity(template.len() + 12);
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '^' && i + 1 < chars.len() {
            if chars[i + 1] == '^' {
                out.push('^');
                i += 2;
                continue;
            }
            // Check "^10" before "^1" so 10th level is parsed unambiguously.
            if i + 2 < chars.len() && chars[i + 1] == '1' && chars[i + 2] == '0' {
                let val = counters[9];
                out.push_str(&format_script_number(scripts[9], val, user_chars[9]));
                i += 3;
                continue;
            }
            if let Some(d) = chars[i + 1].to_digit(10)
                && (1..=9).contains(&d)
            {
                let ref_idx = (d - 1) as usize;
                let val = counters[ref_idx];
                out.push_str(&format_script_number(
                    scripts[ref_idx],
                    val,
                    user_chars[ref_idx],
                ));
                i += 2;
                continue;
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Unique key identifying an independent 10-level counter stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NumberingStreamKey {
    pub is_outline: bool,
    pub numbering_id: u16,
}

/// Optional per-level script/user-char override layered over a [`RichNumberingDef`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendedNumberingSpec {
    pub definition: RichNumberingDef,
    /// Per-level script (defaults to `HancomNumberScript::from(level.num_format)`).
    pub scripts: [HancomNumberScript; MAX_NUMBERING_LEVELS],
    /// Per-level optional user character when `UserChar` is active.
    pub user_chars: [Option<char>; MAX_NUMBERING_LEVELS],
    /// Whether advancing a higher level automatically resets all deeper levels (`true` in Hancom).
    pub auto_restart_sublevels: bool,
}

impl From<RichNumberingDef> for ExtendedNumberingSpec {
    fn from(definition: RichNumberingDef) -> Self {
        let scripts =
            std::array::from_fn(|i| HancomNumberScript::from(definition.levels[i].num_format));
        Self {
            definition,
            scripts,
            user_chars: [None; MAX_NUMBERING_LEVELS],
            auto_restart_sublevels: true,
        }
    }
}

/// Active 10-level counter state for a single outline or numbering stream.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LevelCounterState {
    /// Current 1-based counter per level (`0` means uninitialized / reset).
    pub counters: [u32; MAX_NUMBERING_LEVELS],
    /// Most recently active 0-based level (`None` before first item).
    pub last_level: Option<usize>,
}

/// Result of advancing a numbered/outline paragraph.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedNumbering {
    pub numbering_id: u16,
    /// 0-based level (`0..=9`).
    pub level: u8,
    /// Formatted prefix label (e.g. `"1.2.3."`, `"가."`, `"(①)"`).
    pub label: String,
    /// Snapshot of all 10 active counters after this advance.
    pub counters: [u32; MAX_NUMBERING_LEVELS],
    /// Effective `CharShape` ID (`None` if inheriting paragraph's CharShape).
    pub char_shape_id: Option<u16>,
}

/// Complete Hancom 10-level cascading outline & list numbering engine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NumberingEngine {
    specs: BTreeMap<u16, ExtendedNumberingSpec>,
    streams: BTreeMap<NumberingStreamKey, LevelCounterState>,
}

impl NumberingEngine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a standard [`RichNumberingDef`].
    pub fn register_definition(&mut self, def: RichNumberingDef) {
        let id = def.id;
        self.specs.insert(id, ExtendedNumberingSpec::from(def));
    }

    /// Register an [`ExtendedNumberingSpec`] (supporting native Korean / parenthesized overrides).
    pub fn register_extended(&mut self, spec: ExtendedNumberingSpec) {
        let id = spec.definition.id;
        self.specs.insert(id, spec);
    }

    /// Look up a registered specification, falling back to Hancom's built-in 10-level default.
    pub fn spec_or_default(&self, numbering_id: u16) -> ExtendedNumberingSpec {
        self.specs.get(&numbering_id).cloned().unwrap_or_else(|| {
            let mut def = RichNumberingDef {
                id: numbering_id,
                ..RichNumberingDef::default()
            };
            def.id = numbering_id;
            ExtendedNumberingSpec::from(def)
        })
    }

    /// Reset all counters for a specific stream (e.g. on section break or explicit restart).
    pub fn reset_stream(&mut self, key: NumberingStreamKey) {
        self.streams.remove(&key);
    }

    /// Force a specific 0-based level counter to start at `start_value` on its next advance
    /// and clear all deeper levels `level + 1..10`.
    pub fn set_level_start(&mut self, key: NumberingStreamKey, level: u8, start_value: u32) {
        let lvl = usize::from(level).min(MAX_NUMBERING_LEVELS - 1);
        let state = self.streams.entry(key).or_default();
        // Store start_value - 1 so the next advance lands exactly on start_value (or use override).
        state.counters[lvl] = start_value.saturating_sub(1);
        state.counters[(lvl + 1)..].fill(0);
    }

    /// Inspect current counter values for a stream without advancing.
    pub fn current_counters(&self, key: NumberingStreamKey) -> [u32; MAX_NUMBERING_LEVELS] {
        self.streams
            .get(&key)
            .map(|s| s.counters)
            .unwrap_or([0; MAX_NUMBERING_LEVELS])
    }

    /// Advance the numbering engine for a paragraph using its `ParaShape` and restart policy.
    ///
    /// Returns `None` when `para_shape.heading_kind` is `None` or `Bullet`.
    pub fn advance_paragraph(
        &mut self,
        para_shape: &ParaShape,
        section_outline_numbering_id: u16,
        restart: NumberingRestart,
    ) -> Option<ResolvedNumbering> {
        let (is_outline, numbering_id) = match para_shape.heading_kind {
            HeadingKind::Outline => {
                let id = if para_shape.heading_id != 0 {
                    para_shape.heading_id
                } else {
                    section_outline_numbering_id
                };
                (true, id)
            }
            HeadingKind::Number => (false, para_shape.heading_id),
            HeadingKind::None | HeadingKind::Bullet => return None,
        };
        Some(self.advance(is_outline, numbering_id, para_shape.heading_level, restart))
    }

    /// Advance a 0-based `level` (`0..=9`) in `(is_outline, numbering_id)`.
    pub fn advance(
        &mut self,
        is_outline: bool,
        numbering_id: u16,
        level: u8,
        restart: NumberingRestart,
    ) -> ResolvedNumbering {
        let spec = self.spec_or_default(numbering_id);
        let lvl = usize::from(level).min(MAX_NUMBERING_LEVELS - 1);
        let key = NumberingStreamKey {
            is_outline,
            numbering_id,
        };
        let state = self.streams.entry(key).or_default();

        // Determine per-level start number (level 0 also honors RichNumberingDef.start if level start == 1).
        let level_start = |idx: usize| -> u32 {
            let s = spec.definition.levels[idx].start_number.max(1);
            if idx == 0 && s == 1 && spec.definition.start > 1 {
                u32::from(spec.definition.start)
            } else {
                s
            }
        };

        // Ensure skipped ancestor levels are initialized to their start number so templates
        // like "^1.^2.^3." never render "0.0.1." if level 3 appears before level 1/2.
        for (anc, counter) in state.counters.iter_mut().enumerate().take(lvl) {
            if *counter == 0 {
                *counter = level_start(anc);
            }
        }

        // Advance or restart target level.
        match restart {
            NumberingRestart::NewStart => {
                state.counters[lvl] = level_start(lvl);
            }
            NumberingRestart::ContinuePrevious => {
                if state.counters[lvl] == 0 {
                    state.counters[lvl] = level_start(lvl);
                } else {
                    state.counters[lvl] = state.counters[lvl].saturating_add(1);
                }
            }
        }

        // Auto-restart all deeper levels on higher-level transitions (Hancom canonical behavior).
        if spec.auto_restart_sublevels {
            state.counters[(lvl + 1)..].fill(0);
        }
        state.last_level = Some(lvl);

        let counters = state.counters;
        let level_def = &spec.definition.levels[lvl];
        let label = interpolate_template(
            &level_def.format_string,
            &counters,
            &spec.scripts,
            &spec.user_chars,
        );
        let char_shape_id = if level_def.inherits_char_shape() {
            None
        } else {
            u16::try_from(level_def.char_shape_id).ok()
        };

        ResolvedNumbering {
            numbering_id,
            level: lvl as u8,
            label,
            counters,
            char_shape_id,
        }
    }
}

/// Computed horizontal geometry for a numbering or bullet marker and its hanging indent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MarkerPosition {
    /// X coordinate where the marker box starts (px, relative to column content origin).
    pub slot_x_px: f64,
    /// Allocated width of the marker alignment slot (px).
    pub slot_width_px: f64,
    /// Exact X coordinate where the marker glyph/text itself is drawn (after Left/Center/Right alignment).
    pub glyph_x_px: f64,
    /// Measured width of the marker glyph/text (px).
    pub glyph_width_px: f64,
    /// Gap between marker and first-line text (`text_distance`, px).
    pub text_distance_px: f64,
    /// X coordinate where the paragraph's first line text starts (px).
    pub first_line_text_x_px: f64,
    /// X coordinate where wrapped continuation lines (`line >= 1`) start (px).
    pub continuation_line_x_px: f64,
    /// `true` when `auto_indent` expanded the gutter to prevent marker/text collision.
    pub auto_indent_expanded: bool,
}

/// Compute Hancom hanging-indent marker positioning for a numbering or bullet level.
///
/// Implements HWP/HWPX `NumberingLevel` layout semantics:
/// - `text_offset_type == Percent`: gap = `font_size_px * (text_distance.raw() / 100.0)`
/// - `text_offset_type == HwpUnit`: gap = `text_distance.to_px()`
/// - `use_inst_width`: slot width derives from actual marker width + `width_adjust`;
///   otherwise slot width uses `width_adjust` (clamped at least to `marker_width_px`).
/// - `align`: aligns the marker glyph Left, Center, or Right within its gutter slot.
/// - `auto_indent`: guarantees non-overlapping first-line and continuation-line text starts.
pub fn compute_marker_position(
    level: &NumberingLevel,
    para_shape: &ParaShape,
    marker_width_px: f64,
    font_size_px: f64,
) -> MarkerPosition {
    let mw = marker_width_px.max(0.0);
    let fs = font_size_px.max(1.0);
    let margin_left_px = para_shape.margin_left.to_px().max(0.0);
    let indent_px = para_shape.indent.to_px();
    let width_adjust_px = level.width_adjust.to_px();

    let text_distance_px = match level.text_offset_type {
        TextOffsetType::Percent => {
            (fs * (f64::from(level.text_distance.raw().max(0)) / 100.0)).max(0.0)
        }
        TextOffsetType::HwpUnit => level.text_distance.to_px().max(0.0),
    };

    // First-line origin: when `indent < 0` (hanging indent), marker sits left of `margin_left`.
    let slot_x_px = (margin_left_px + indent_px).max(0.0);
    let hanging_gutter_px = (margin_left_px - slot_x_px).max(0.0);

    // Slot width per `use_inst_width` + `width_adjust`.
    let raw_slot_w = if level.use_inst_width {
        (mw + width_adjust_px).max(mw)
    } else {
        width_adjust_px.max(mw)
    };
    let slot_width_px = raw_slot_w.max(hanging_gutter_px.saturating_sub_f64(text_distance_px));

    // Align marker glyph inside `[slot_x_px, slot_x_px + slot_width_px]`.
    let glyph_x_px = match level.align {
        NumberingAlign::Left => slot_x_px,
        NumberingAlign::Center => slot_x_px + ((slot_width_px - mw) * 0.5).max(0.0),
        NumberingAlign::Right => slot_x_px + (slot_width_px - mw).max(0.0),
    };

    let marker_end_x = slot_x_px + slot_width_px + text_distance_px;
    let (first_line_text_x_px, continuation_line_x_px, auto_indent_expanded) = if level.auto_indent
    {
        if marker_end_x > margin_left_px + 1e-6 {
            (marker_end_x, marker_end_x, true)
        } else {
            (margin_left_px.max(marker_end_x), margin_left_px, false)
        }
    } else {
        (marker_end_x, margin_left_px, false)
    };

    MarkerPosition {
        slot_x_px,
        slot_width_px,
        glyph_x_px,
        glyph_width_px: mw,
        text_distance_px,
        first_line_text_x_px,
        continuation_line_x_px,
        auto_indent_expanded,
    }
}

trait SaturatingSubF64 {
    fn saturating_sub_f64(self, rhs: f64) -> f64;
}

impl SaturatingSubF64 for f64 {
    #[inline]
    fn saturating_sub_f64(self, rhs: f64) -> f64 {
        (self - rhs).max(0.0)
    }
}

/// Visual payload of a resolved bullet marker (text glyph, checkable box, or embedded image).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BulletVisual {
    /// Standard Unicode glyph bullet (`•`, `▪`, `◦`, etc.).
    Glyph(char),
    /// Checkable task-list bullet (`checked` selects `check_bullet_char` vs `bullet_char`).
    Checkable { glyph: char, checked: bool },
    /// Embedded image bullet positioned inside `image_rect` relative to line top-left.
    Image {
        bin_data_id: u16,
        image_fill: ImageFill,
        /// Optical vertical-centered placement rect relative to `(column_x, line_top_y)`.
        image_rect: RectPx,
    },
}

/// Complete resolved bullet marker with both visual payload and hanging-indent positioning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedBullet {
    pub bullet_id: u16,
    pub visual: BulletVisual,
    pub position: MarkerPosition,
    /// Optional explicit `CharShape` ID (`None` = inherit paragraph CharShape).
    pub char_shape_id: Option<u16>,
    /// Optical baseline offset from line top (px) for text/checkable glyphs.
    pub baseline_offset_px: f64,
}

/// Input metrics for resolving a text, checkable, or image bullet.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BulletLayoutContext {
    pub font_size_px: f64,
    pub line_ascent_px: f64,
    pub line_descent_px: f64,
    pub line_height_px: f64,
    /// Measured advance of text/checkable bullet glyph (if `<= 0.0`, defaults to `0.65 * font_size_px`).
    pub glyph_advance_px: f64,
    /// Intrinsic pixel dimensions `(width, height)` of an image bullet (if `use_image == true`).
    pub image_intrinsic_px: Option<(f64, f64)>,
    /// Whether a checkable bullet paragraph is currently checked.
    pub is_checked: bool,
}

impl BulletLayoutContext {
    pub fn from_font_size(font_size_px: f64) -> Self {
        let fs = font_size_px.max(1.0);
        Self {
            font_size_px: fs,
            line_ascent_px: fs * 0.85,
            line_descent_px: fs * 0.15,
            line_height_px: fs * 1.6,
            glyph_advance_px: fs * 0.65,
            image_intrinsic_px: None,
            is_checked: false,
        }
    }
}

/// Resolve visual payload and exact hanging-indent/vertical alignment for a [`RichBulletDef`].
pub fn resolve_bullet_layout(
    bullet: &RichBulletDef,
    para_shape: &ParaShape,
    ctx: &BulletLayoutContext,
) -> ResolvedBullet {
    let fs = ctx.font_size_px.max(1.0);
    let ink_h = (ctx.line_ascent_px + ctx.line_descent_px).max(1.0);
    let half_leading = ((ctx.line_height_px - ink_h) * 0.5).max(0.0);
    let baseline_offset_px = half_leading + ctx.line_ascent_px;

    let char_shape_id = if bullet.head.inherits_char_shape() {
        None
    } else {
        u16::try_from(bullet.head.char_shape_id).ok()
    };

    if bullet.use_image
        && let Some(img_fill) = &bullet.image_fill
    {
        // Hancom scales image bullets to fit cap-height (~0.82 * font_size) preserving aspect ratio,
        // vertically centered on the optical cap-height midpoint above the baseline.
        let target_h = (fs * 0.82).max(2.0);
        let (img_w, img_h) = match ctx.image_intrinsic_px {
            Some((iw, ih)) if iw > 0.0 && ih > 0.0 => {
                let scale = target_h / ih;
                ((iw * scale).clamp(2.0, fs * 2.5), target_h)
            }
            _ => (target_h, target_h),
        };
        let position = compute_marker_position(&bullet.head, para_shape, img_w, fs);
        let cap_mid_y = baseline_offset_px - (ctx.line_ascent_px * 0.45);
        let img_y = (cap_mid_y - img_h * 0.5).max(0.0);

        return ResolvedBullet {
            bullet_id: bullet.id,
            visual: BulletVisual::Image {
                bin_data_id: img_fill.bin_data_id,
                image_fill: img_fill.clone(),
                image_rect: RectPx {
                    x: position.glyph_x_px,
                    y: img_y,
                    width: img_w,
                    height: img_h,
                },
            },
            position,
            char_shape_id,
            baseline_offset_px,
        };
    }

    let glyph_w = if ctx.glyph_advance_px > 0.0 {
        ctx.glyph_advance_px
    } else {
        fs * 0.65
    };
    let position = compute_marker_position(&bullet.head, para_shape, glyph_w, fs);

    let visual = if let Some(checked_ch) = bullet.check_bullet_char {
        let active_ch = if ctx.is_checked {
            checked_ch
        } else {
            bullet.bullet_char
        };
        BulletVisual::Checkable {
            glyph: active_ch,
            checked: ctx.is_checked,
        }
    } else {
        BulletVisual::Glyph(bullet.bullet_char)
    };

    ResolvedBullet {
        bullet_id: bullet.id,
        visual,
        position,
        char_shape_id,
        baseline_offset_px,
    }
}

/// Convenience helper: construct a standard Korean legal/administrative 10-level cascading
/// outline definition (`1.` -> `가.` -> `1)` -> `가)` -> `(1)` -> `(가)` -> `①` -> `㉮` -> `a.` -> `i.`)
/// or hierarchical decimal (`^1.` -> `^1.^2.` -> `^1.^2.^3.` ...).
pub fn preset_decimal_cascading_numbering(id: u16) -> RichNumberingDef {
    RichNumberingDef {
        id,
        start: 1,
        levels: [
            NumberingLevel::for_level(1, "^1.", NumberFormat::Digit),
            NumberingLevel::for_level(2, "^1.^2.", NumberFormat::Digit),
            NumberingLevel::for_level(3, "^1.^2.^3.", NumberFormat::Digit),
            NumberingLevel::for_level(4, "^1.^2.^3.^4.", NumberFormat::Digit),
            NumberingLevel::for_level(5, "^1.^2.^3.^4.^5.", NumberFormat::Digit),
            NumberingLevel::for_level(6, "^1.^2.^3.^4.^5.^6.", NumberFormat::Digit),
            NumberingLevel::for_level(7, "^1.^2.^3.^4.^5.^6.^7.", NumberFormat::Digit),
            NumberingLevel::for_level(8, "^1.^2.^3.^4.^5.^6.^7.^8.", NumberFormat::Digit),
            NumberingLevel::for_level(9, "^1.^2.^3.^4.^5.^6.^7.^8.^9.", NumberFormat::Digit),
            NumberingLevel::for_level(10, "^1.^2.^3.^4.^5.^6.^7.^8.^9.^10.", NumberFormat::Digit),
        ],
        raw_data: None,
    }
}

/// Convenience helper: build a checkable bullet definition (`☐` unchecked / `☑` checked) with hanging indent.
pub fn preset_checkable_bullet(id: u16, distance_hwp: HwpUnit) -> RichBulletDef {
    let mut head = NumberingLevel::for_level(1, "", NumberFormat::Digit);
    head.text_offset_type = TextOffsetType::HwpUnit;
    head.text_distance = distance_hwp;
    head.auto_indent = true;
    RichBulletDef {
        id,
        head,
        bullet_char: '☐',
        check_bullet_char: Some('☑'),
        use_image: false,
        image_fill: None,
        raw_data: None,
    }
}
