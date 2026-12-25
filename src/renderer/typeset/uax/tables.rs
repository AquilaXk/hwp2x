//! Bit-Packed Two-Stage Unicode Property Tables for O(1) Branchless Classification.
//!
//! Packs five orthogonal Unicode/CJK typesetting properties plus three fast-path flags into a
//! single 32-bit word (`PackedCharProps`):
//! - `LineBreakClass` (all 43 UAX #14 classes, 6 bits)
//! - `WordBreakClass` (UAX #29 WB classes, 5 bits)
//! - `SentenceBreakClass` (UAX #29 SB classes, 4 bits)
//! - `EastAsianWidth` (UAX #11 EAW, 3 bits)
//! - `CjkPunctClass` (KLREQ/JLREQ punctuation classes, 3 bits)
//! - Flags: `Extended_Pictographic`, `Hangul`, `CjkIdeograph` (3 bits)
//!
//! BMP codepoints (`U+0000..=U+FFFF`) are resolved via a deduplicated two-stage page table
//! (`PAGE_SIZE = 64`, 1,024 Stage-1 indices pointing into compact deduplicated Stage-2 pages)
//! for branchless O(1) lookup with minimal memory footprint (~20–30 KB).
//! Supplementary planes (`U+10000..=U+10FFFF`) use a compact SMP emoji page table plus O(1)
//! plane range classification. 100% pure Rust and WASM-safe.

use std::sync::OnceLock;

/// All 43 UAX #14 Unicode Line Breaking Classes (Unicode 15.x).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LineBreakClass {
    /// Mandatory Break (`VT`, `FF`, `LS`, `PS`)
    BK = 0,
    /// Carriage Return (`\r`)
    CR = 1,
    /// Line Feed (`\n`)
    LF = 2,
    /// Combining Mark
    CM = 3,
    /// Next Line (`U+0085`)
    NL = 4,
    /// Surrogate (`U+D800..=U+DFFF`)
    SG = 5,
    /// Word Joiner (`U+2060`, `U+FEFF`)
    WJ = 6,
    /// Zero Width Space (`U+200B`)
    ZW = 7,
    /// Non-breaking Glue (`NBSP`, `U+2011`, `NNBSP`, etc.)
    GL = 8,
    /// Space (`U+0020`)
    SP = 9,
    /// Zero Width Joiner (`U+200D`)
    ZWJ = 10,
    /// Break Opportunity Before and After (`—` U+2014)
    B2 = 11,
    /// Break After (`TAB`, `SHY`, `—` dashes, spaces, `U+3000`, etc.)
    BA = 12,
    /// Break Before (`´`, etc.)
    BB = 13,
    /// Hyphen (`-` U+002D)
    HY = 14,
    /// Contingent Break Opportunity (`U+FFFC`)
    CB = 15,
    /// Close Punctuation (`}`, `」`, `）`, `。`, `、`, etc.)
    CL = 16,
    /// Close Parenthesis (`)`, `]`)
    CP = 17,
    /// Exclamation / Interrogation (`!`, `?`, `！`, `？`)
    EX = 18,
    /// Inseparable (`…`, `‥`)
    IN = 19,
    /// Nonstarter (`・`, `ー`, `：`, `；`, `々`, etc.)
    NS = 20,
    /// Open Punctuation (`(`, `[`, `{`, `「`, `（`, etc.)
    OP = 21,
    /// Quotation (`"`, `'`, `“`, `”`, `‘`, `’`, `«`, `»`)
    QU = 22,
    /// Infix Numeric Separator (`,`, `.`, `:`, `;`)
    IS = 23,
    /// Numeric (`0-9`, Arabic-Indic digits, fullwidth digits)
    NU = 24,
    /// Postfix Numeric (`%`, `¢`, `°`, `‰`, `℃`, `℉`)
    PO = 25,
    /// Prefix Numeric (`$`, `+`, `\`, `£`, `¥`, `€`, `₩`, `±`)
    PR = 26,
    /// Symbols Allowing Break After (`/`)
    SY = 27,
    /// Ambiguous (Alphabetic or Ideographic)
    AI = 28,
    /// Alphabetic
    AL = 29,
    /// Conditional Japanese Starter (small hiragana/katakana)
    CJ = 30,
    /// Emoji Base
    EB = 31,
    /// Emoji Modifier (Fitzpatrick skin tone modifiers)
    EM = 32,
    /// Hangul LV Syllable
    H2 = 33,
    /// Hangul LVT Syllable
    H3 = 34,
    /// Hebrew Letter
    HL = 35,
    /// Ideographic (CJK, Kana, Emoji)
    ID = 36,
    /// Hangul L Jamo (Choseong)
    JL = 37,
    /// Hangul V Jamo (Jungseong)
    JV = 38,
    /// Hangul T Jamo (Jongseong)
    JT = 39,
    /// Regional Indicator (`U+1F1E6..=U+1F1FF`)
    RI = 40,
    /// Complex Context Dependent (Thai, Lao, Myanmar, Khmer)
    SA = 41,
    /// Unknown / Unassigned
    XX = 42,
}

impl LineBreakClass {
    /// Total number of UAX #14 line breaking classes.
    pub const COUNT: usize = 43;

    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::BK,
            1 => Self::CR,
            2 => Self::LF,
            3 => Self::CM,
            4 => Self::NL,
            5 => Self::SG,
            6 => Self::WJ,
            7 => Self::ZW,
            8 => Self::GL,
            9 => Self::SP,
            10 => Self::ZWJ,
            11 => Self::B2,
            12 => Self::BA,
            13 => Self::BB,
            14 => Self::HY,
            15 => Self::CB,
            16 => Self::CL,
            17 => Self::CP,
            18 => Self::EX,
            19 => Self::IN,
            20 => Self::NS,
            21 => Self::OP,
            22 => Self::QU,
            23 => Self::IS,
            24 => Self::NU,
            25 => Self::PO,
            26 => Self::PR,
            27 => Self::SY,
            28 => Self::AI,
            29 => Self::AL,
            30 => Self::CJ,
            31 => Self::EB,
            32 => Self::EM,
            33 => Self::H2,
            34 => Self::H3,
            35 => Self::HL,
            36 => Self::ID,
            37 => Self::JL,
            38 => Self::JV,
            39 => Self::JT,
            40 => Self::RI,
            41 => Self::SA,
            _ => Self::XX,
        }
    }

    #[inline]
    pub const fn as_usize(self) -> usize {
        self as usize
    }

    #[inline]
    pub const fn is_hangul_syllable_or_jamo(self) -> bool {
        matches!(self, Self::H2 | Self::H3 | Self::JL | Self::JV | Self::JT)
    }

    #[inline]
    pub const fn is_hard_break(self) -> bool {
        matches!(self, Self::BK | Self::CR | Self::LF | Self::NL)
    }
}

/// UAX #29 Word Break Property Classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum WordBreakClass {
    Other = 0,
    CR = 1,
    LF = 2,
    Newline = 3,
    Extend = 4,
    ZWJ = 5,
    RegionalIndicator = 6,
    Format = 7,
    Katakana = 8,
    HebrewLetter = 9,
    ALetter = 10,
    SingleQuote = 11,
    DoubleQuote = 12,
    MidNumLet = 13,
    MidLetter = 14,
    MidNum = 15,
    Numeric = 16,
    ExtendNumLet = 17,
    WSegSpace = 18,
}

impl WordBreakClass {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CR,
            2 => Self::LF,
            3 => Self::Newline,
            4 => Self::Extend,
            5 => Self::ZWJ,
            6 => Self::RegionalIndicator,
            7 => Self::Format,
            8 => Self::Katakana,
            9 => Self::HebrewLetter,
            10 => Self::ALetter,
            11 => Self::SingleQuote,
            12 => Self::DoubleQuote,
            13 => Self::MidNumLet,
            14 => Self::MidLetter,
            15 => Self::MidNum,
            16 => Self::Numeric,
            17 => Self::ExtendNumLet,
            18 => Self::WSegSpace,
            _ => Self::Other,
        }
    }

    #[inline]
    pub const fn is_ah_letter(self) -> bool {
        matches!(self, Self::ALetter | Self::HebrewLetter)
    }

    #[inline]
    pub const fn is_mid_num_let_q(self) -> bool {
        matches!(self, Self::MidNumLet | Self::SingleQuote)
    }

    #[inline]
    pub const fn is_newline_like(self) -> bool {
        matches!(self, Self::CR | Self::LF | Self::Newline)
    }
}

/// UAX #29 Sentence Break Property Classes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum SentenceBreakClass {
    Other = 0,
    CR = 1,
    LF = 2,
    Extend = 3,
    Sep = 4,
    Format = 5,
    Sp = 6,
    Lower = 7,
    Upper = 8,
    OLetter = 9,
    Numeric = 10,
    ATerm = 11,
    STerm = 12,
    Close = 13,
    SContinue = 14,
}

impl SentenceBreakClass {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::CR,
            2 => Self::LF,
            3 => Self::Extend,
            4 => Self::Sep,
            5 => Self::Format,
            6 => Self::Sp,
            7 => Self::Lower,
            8 => Self::Upper,
            9 => Self::OLetter,
            10 => Self::Numeric,
            11 => Self::ATerm,
            12 => Self::STerm,
            13 => Self::Close,
            14 => Self::SContinue,
            _ => Self::Other,
        }
    }

    #[inline]
    pub const fn is_para_sep(self) -> bool {
        matches!(self, Self::Sep | Self::CR | Self::LF)
    }

    #[inline]
    pub const fn is_term(self) -> bool {
        matches!(self, Self::ATerm | Self::STerm)
    }
}

/// UAX #11 East Asian Width Property.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum EastAsianWidth {
    /// Narrow (`Na`): ASCII, etc.
    Narrow = 0,
    /// Halfwidth (`H`): Halfwidth Katakana, etc.
    Halfwidth = 1,
    /// Neutral (`N`): Non-East-Asian scripts (Arabic, Hebrew, etc.)
    Neutral = 2,
    /// Ambiguous (`A`): Greek, Cyrillic, box drawing, curly quotes
    Ambiguous = 3,
    /// Wide (`W`): Hangul, CJK Ideographs, Hiragana, Katakana, Emoji
    Wide = 4,
    /// Fullwidth (`F`): Fullwidth ASCII & punctuation forms (`U+FF01..=U+FF60`, `U+3000`)
    Fullwidth = 5,
}

impl EastAsianWidth {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Narrow,
            1 => Self::Halfwidth,
            2 => Self::Neutral,
            3 => Self::Ambiguous,
            4 => Self::Wide,
            5 => Self::Fullwidth,
            _ => Self::Neutral,
        }
    }

    /// True if `Fullwidth`, `Wide`, or `Halfwidth` (East Asian width category used in UAX #14 LB30).
    #[inline]
    pub const fn is_east_asian_fwh(self) -> bool {
        matches!(self, Self::Fullwidth | Self::Wide | Self::Halfwidth)
    }

    /// True if visually occupies a full 1em CJK square (`Wide` or `Fullwidth`).
    #[inline]
    pub const fn is_full_em(self) -> bool {
        matches!(self, Self::Wide | Self::Fullwidth)
    }
}

/// KLREQ / JLREQ CJK Punctuation Classification for `약물 압축` & optical hanging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CjkPunctClass {
    None = 0,
    /// Full-width opening brackets & quotes (`「`, `『`, `（`, `［`, `〈`, `《`, `【`, `“`, `‘`)
    Open = 1,
    /// Full-width closing brackets & quotes (`」`, `』`, `）`, `］`, `〉`, `》`, `】`, `”`, `’`)
    Close = 2,
    /// Full-width full stops (`。`, `．`)
    FullStop = 3,
    /// Full-width commas (`、`, `，`)
    Comma = 4,
    /// Full-width middle dots & centered colons (`・`, `·`, `：`, `；`)
    MiddleDot = 5,
    /// Inseparable dashes & ellipses (`…`, `‥`, `—`, `―`, `〜`, `～`)
    Inseparable = 6,
}

impl CjkPunctClass {
    #[inline]
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Open,
            2 => Self::Close,
            3 => Self::FullStop,
            4 => Self::Comma,
            5 => Self::MiddleDot,
            6 => Self::Inseparable,
            _ => Self::None,
        }
    }

    #[inline]
    pub const fn is_punct(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Bit-packed 32-bit character property descriptor.
///
/// Bit layout:
/// - `0..6`   (6 bits): [`LineBreakClass`] (0..=42)
/// - `6..11`  (5 bits): [`WordBreakClass`] (0..=18)
/// - `11..15` (4 bits): [`SentenceBreakClass`] (0..=14)
/// - `15..18` (3 bits): [`EastAsianWidth`] (0..=5)
/// - `18..21` (3 bits): [`CjkPunctClass`] (0..=6)
/// - `21`     (1 bit):  `is_extended_pictographic`
/// - `22`     (1 bit):  `is_hangul`
/// - `23`     (1 bit):  `is_cjk_ideograph`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PackedCharProps(pub u32);

impl PackedCharProps {
    const LB_MASK: u32 = 0x3F;
    const WB_SHIFT: u32 = 6;
    const WB_MASK: u32 = 0x1F;
    const SB_SHIFT: u32 = 11;
    const SB_MASK: u32 = 0x0F;
    const EAW_SHIFT: u32 = 15;
    const EAW_MASK: u32 = 0x07;
    const CJK_SHIFT: u32 = 18;
    const CJK_MASK: u32 = 0x07;
    const FLAG_EXT_PICTOGRAPHIC: u32 = 1 << 21;
    const FLAG_HANGUL: u32 = 1 << 22;
    const FLAG_CJK_IDEOGRAPH: u32 = 1 << 23;

    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub const fn pack(
        lb: LineBreakClass,
        wb: WordBreakClass,
        sb: SentenceBreakClass,
        eaw: EastAsianWidth,
        cjk: CjkPunctClass,
        ext_picto: bool,
        hangul: bool,
        cjk_ideograph: bool,
    ) -> Self {
        let mut raw = (lb as u32) & Self::LB_MASK;
        raw |= ((wb as u32) & Self::WB_MASK) << Self::WB_SHIFT;
        raw |= ((sb as u32) & Self::SB_MASK) << Self::SB_SHIFT;
        raw |= ((eaw as u32) & Self::EAW_MASK) << Self::EAW_SHIFT;
        raw |= ((cjk as u32) & Self::CJK_MASK) << Self::CJK_SHIFT;
        if ext_picto {
            raw |= Self::FLAG_EXT_PICTOGRAPHIC;
        }
        if hangul {
            raw |= Self::FLAG_HANGUL;
        }
        if cjk_ideograph {
            raw |= Self::FLAG_CJK_IDEOGRAPH;
        }
        Self(raw)
    }

    #[inline]
    pub const fn line_break(self) -> LineBreakClass {
        LineBreakClass::from_u8((self.0 & Self::LB_MASK) as u8)
    }

    #[inline]
    pub const fn word_break(self) -> WordBreakClass {
        WordBreakClass::from_u8(((self.0 >> Self::WB_SHIFT) & Self::WB_MASK) as u8)
    }

    #[inline]
    pub const fn sentence_break(self) -> SentenceBreakClass {
        SentenceBreakClass::from_u8(((self.0 >> Self::SB_SHIFT) & Self::SB_MASK) as u8)
    }

    #[inline]
    pub const fn east_asian_width(self) -> EastAsianWidth {
        EastAsianWidth::from_u8(((self.0 >> Self::EAW_SHIFT) & Self::EAW_MASK) as u8)
    }

    #[inline]
    pub const fn cjk_punct(self) -> CjkPunctClass {
        CjkPunctClass::from_u8(((self.0 >> Self::CJK_SHIFT) & Self::CJK_MASK) as u8)
    }

    #[inline]
    pub const fn is_extended_pictographic(self) -> bool {
        (self.0 & Self::FLAG_EXT_PICTOGRAPHIC) != 0
    }

    #[inline]
    pub const fn is_hangul(self) -> bool {
        (self.0 & Self::FLAG_HANGUL) != 0
    }

    #[inline]
    pub const fn is_cjk_ideograph(self) -> bool {
        (self.0 & Self::FLAG_CJK_IDEOGRAPH) != 0
    }
}

/// Two-stage lookup table page geometry for BMP (`U+0000..=U+FFFF`).
const PAGE_SHIFT: u32 = 6;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT; // 64 entries per page
const PAGE_MASK: usize = PAGE_SIZE - 1;
const BMP_PAGES: usize = 65536 / PAGE_SIZE; // 1,024 pages

/// Compact SMP Emoji block (`U+1F000..=U+1FBFF`) page table geometry.
const SMP_EMOJI_START: u32 = 0x1F000;
const SMP_EMOJI_END: u32 = 0x1FBFF;
const SMP_EMOJI_PAGES: usize = ((SMP_EMOJI_END - SMP_EMOJI_START + 1) as usize) / PAGE_SIZE; // 48 pages

/// Introspection statistics for the bit-packed two-stage property table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PropertyTableStats {
    pub bmp_stage1_entries: usize,
    pub bmp_unique_stage2_pages: usize,
    pub smp_emoji_stage1_entries: usize,
    pub smp_emoji_unique_stage2_pages: usize,
    pub total_bytes: usize,
}

/// Deduplicated two-stage Unicode property table.
///
/// Lookup for any BMP codepoint is strictly branchless:
/// `stage2[stage1[cp >> 6] as usize + (cp & 63)]`.
pub struct UnicodePropertyTable {
    /// Pre-multiplied base offsets into `bmp_stage2` (index = `page_idx * PAGE_SIZE`).
    bmp_stage1: [u16; BMP_PAGES],
    bmp_stage2: Box<[u32]>,
    /// Pre-multiplied base offsets into `smp_stage2` for `U+1F000..=U+1FBFF`.
    smp_stage1: [u16; SMP_EMOJI_PAGES],
    smp_stage2: Box<[u32]>,
}

impl UnicodePropertyTable {
    fn build() -> Self {
        let mut bmp_stage1 = [0u16; BMP_PAGES];
        let mut bmp_pages: Vec<[u32; PAGE_SIZE]> = Vec::with_capacity(128);

        for (page_idx, stage1_slot) in bmp_stage1.iter_mut().enumerate() {
            let base_cp = (page_idx as u32) << PAGE_SHIFT;
            let mut page = [0u32; PAGE_SIZE];
            for (slot, entry) in page.iter_mut().enumerate() {
                *entry = compute_packed_props_u32(base_cp + slot as u32).0;
            }
            let target_idx = if let Some(existing) = bmp_pages.iter().position(|p| p == &page) {
                existing
            } else {
                let idx = bmp_pages.len();
                bmp_pages.push(page);
                idx
            };
            *stage1_slot = (target_idx * PAGE_SIZE) as u16;
        }

        let mut bmp_stage2 = Vec::with_capacity(bmp_pages.len() * PAGE_SIZE);
        for page in &bmp_pages {
            bmp_stage2.extend_from_slice(page);
        }

        let mut smp_stage1 = [0u16; SMP_EMOJI_PAGES];
        let mut smp_pages: Vec<[u32; PAGE_SIZE]> = Vec::with_capacity(32);

        for (page_idx, stage1_slot) in smp_stage1.iter_mut().enumerate() {
            let base_cp = SMP_EMOJI_START + ((page_idx as u32) << PAGE_SHIFT);
            let mut page = [0u32; PAGE_SIZE];
            for (slot, entry) in page.iter_mut().enumerate() {
                *entry = compute_packed_props_u32(base_cp + slot as u32).0;
            }
            let target_idx = if let Some(existing) = smp_pages.iter().position(|p| p == &page) {
                existing
            } else {
                let idx = smp_pages.len();
                smp_pages.push(page);
                idx
            };
            *stage1_slot = (target_idx * PAGE_SIZE) as u16;
        }

        let mut smp_stage2 = Vec::with_capacity(smp_pages.len() * PAGE_SIZE);
        for page in &smp_pages {
            smp_stage2.extend_from_slice(page);
        }

        Self {
            bmp_stage1,
            bmp_stage2: bmp_stage2.into_boxed_slice(),
            smp_stage1,
            smp_stage2: smp_stage2.into_boxed_slice(),
        }
    }

    /// O(1) lookup for any Unicode scalar value `char`.
    #[inline]
    pub fn lookup(&self, ch: char) -> PackedCharProps {
        self.lookup_u32(ch as u32)
    }

    /// O(1) lookup for any raw Unicode codepoint `u32` (including surrogates).
    #[inline]
    pub fn lookup_u32(&self, cp: u32) -> PackedCharProps {
        if cp < 0x10000 {
            // Branchless two-stage BMP lookup
            let base = self.bmp_stage1[(cp >> PAGE_SHIFT) as usize] as usize;
            return PackedCharProps(self.bmp_stage2[base + ((cp as usize) & PAGE_MASK)]);
        }
        if (SMP_EMOJI_START..=SMP_EMOJI_END).contains(&cp) {
            let rel = cp - SMP_EMOJI_START;
            let base = self.smp_stage1[(rel >> PAGE_SHIFT) as usize] as usize;
            return PackedCharProps(self.smp_stage2[base + ((rel as usize) & PAGE_MASK)]);
        }
        classify_supplementary_fast(cp)
    }

    /// Return table compression and memory footprint statistics.
    pub fn stats(&self) -> PropertyTableStats {
        let bmp_unique = self.bmp_stage2.len() / PAGE_SIZE;
        let smp_unique = self.smp_stage2.len() / PAGE_SIZE;
        let total_bytes = (BMP_PAGES + SMP_EMOJI_PAGES) * std::mem::size_of::<u16>()
            + (self.bmp_stage2.len() + self.smp_stage2.len()) * std::mem::size_of::<u32>();
        PropertyTableStats {
            bmp_stage1_entries: BMP_PAGES,
            bmp_unique_stage2_pages: bmp_unique,
            smp_emoji_stage1_entries: SMP_EMOJI_PAGES,
            smp_emoji_unique_stage2_pages: smp_unique,
            total_bytes,
        }
    }
}

static GLOBAL_TABLE: OnceLock<UnicodePropertyTable> = OnceLock::new();

/// Access the lazily-initialized global two-stage Unicode property table.
#[inline]
pub fn property_table() -> &'static UnicodePropertyTable {
    GLOBAL_TABLE.get_or_init(UnicodePropertyTable::build)
}

/// O(1) lookup of all packed Unicode properties for `ch`.
#[inline]
pub fn char_props(ch: char) -> PackedCharProps {
    property_table().lookup(ch)
}

/// O(1) lookup of [`LineBreakClass`] for `ch`.
#[inline]
pub fn line_break_class(ch: char) -> LineBreakClass {
    char_props(ch).line_break()
}

/// O(1) lookup of [`WordBreakClass`] for `ch`.
#[inline]
pub fn word_break_class(ch: char) -> WordBreakClass {
    char_props(ch).word_break()
}

/// O(1) lookup of [`SentenceBreakClass`] for `ch`.
#[inline]
pub fn sentence_break_class(ch: char) -> SentenceBreakClass {
    char_props(ch).sentence_break()
}

/// O(1) lookup of [`EastAsianWidth`] for `ch`.
#[inline]
pub fn east_asian_width(ch: char) -> EastAsianWidth {
    char_props(ch).east_asian_width()
}

/// O(1) lookup of [`CjkPunctClass`] for `ch`.
#[inline]
pub fn cjk_punct_class(ch: char) -> CjkPunctClass {
    char_props(ch).cjk_punct()
}

// ============================================================================
// Classifier builders (invoked once during stage-2 page table construction)
// ============================================================================

#[inline]
fn classify_supplementary_fast(cp: u32) -> PackedCharProps {
    // SIP/TIP CJK Unified Ideographs Extensions B..I & Compatibility Supplement
    if matches!(
        cp,
        0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x2EBF0..=0x2EE5F
            | 0x2F800..=0x2FA1F
            | 0x30000..=0x3134F
            | 0x31350..=0x323AF
    ) {
        return PackedCharProps::pack(
            LineBreakClass::ID,
            WordBreakClass::Other,
            SentenceBreakClass::OLetter,
            EastAsianWidth::Wide,
            CjkPunctClass::None,
            false,
            false,
            true,
        );
    }
    // Variation Selectors Supplement (U+E0100..=U+E01EF) & Tags (U+E0000..=U+E007F)
    if (0xE0100..=0xE01EF).contains(&cp) || (0xE0020..=0xE007F).contains(&cp) {
        return PackedCharProps::pack(
            LineBreakClass::CM,
            WordBreakClass::Extend,
            SentenceBreakClass::Extend,
            EastAsianWidth::Neutral,
            CjkPunctClass::None,
            false,
            false,
            false,
        );
    }
    // Mathematical Alphanumeric Symbols (U+1D400..=U+1D7FF)
    if (0x1D400..=0x1D7FF).contains(&cp) {
        let is_digit = (0x1D7CE..=0x1D7FF).contains(&cp);
        return PackedCharProps::pack(
            if is_digit {
                LineBreakClass::NU
            } else {
                LineBreakClass::AL
            },
            if is_digit {
                WordBreakClass::Numeric
            } else {
                WordBreakClass::ALetter
            },
            if is_digit {
                SentenceBreakClass::Numeric
            } else {
                SentenceBreakClass::OLetter
            },
            EastAsianWidth::Neutral,
            CjkPunctClass::None,
            false,
            false,
            false,
        );
    }
    // Kana Extended-A/B & Small Kana Extension (U+1AFF0..=U+1B16F)
    if (0x1AFF0..=0x1B16F).contains(&cp) {
        let is_small = (0x1B132..=0x1B167).contains(&cp);
        return PackedCharProps::pack(
            if is_small {
                LineBreakClass::CJ
            } else {
                LineBreakClass::ID
            },
            WordBreakClass::Other,
            SentenceBreakClass::OLetter,
            EastAsianWidth::Wide,
            CjkPunctClass::None,
            false,
            false,
            false,
        );
    }
    // Supplementary PUA (Planes 15 & 16)
    if (0xF0000..=0x10FFFD).contains(&cp) {
        return PackedCharProps::pack(
            LineBreakClass::AI,
            WordBreakClass::Other,
            SentenceBreakClass::Other,
            EastAsianWidth::Ambiguous,
            CjkPunctClass::None,
            false,
            false,
            false,
        );
    }
    // General SMP alphabetic scripts (Deseret, Shavian, Gothic, Adlam, etc.)
    if (0x10000..=0x1EFFF).contains(&cp) {
        return PackedCharProps::pack(
            LineBreakClass::AL,
            WordBreakClass::ALetter,
            SentenceBreakClass::OLetter,
            EastAsianWidth::Neutral,
            CjkPunctClass::None,
            false,
            false,
            false,
        );
    }
    PackedCharProps::pack(
        LineBreakClass::XX,
        WordBreakClass::Other,
        SentenceBreakClass::Other,
        EastAsianWidth::Neutral,
        CjkPunctClass::None,
        false,
        false,
        false,
    )
}

fn compute_packed_props_u32(cp: u32) -> PackedCharProps {
    let lb = classify_lb(cp);
    let wb = classify_wb(cp);
    let sb = classify_sb(cp);
    let eaw = classify_eaw(cp);
    let cjk = classify_cjk_punct(cp);
    let ext_picto = is_extended_pictographic_cp(cp);
    let hangul = is_hangul_cp(cp);
    let cjk_ideo = is_cjk_ideograph_cp(cp);
    PackedCharProps::pack(lb, wb, sb, eaw, cjk, ext_picto, hangul, cjk_ideo)
}

#[inline]
const fn is_hangul_cp(cp: u32) -> bool {
    matches!(
        cp,
        0xAC00..=0xD7A3
            | 0x1100..=0x11FF
            | 0x3130..=0x318F
            | 0xA960..=0xA97C
            | 0xD7B0..=0xD7FB
    )
}

#[inline]
const fn is_cjk_ideograph_cp(cp: u32) -> bool {
    matches!(
        cp,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x3007
    )
}

#[inline]
const fn is_small_kana_cj(cp: u32) -> bool {
    matches!(
        cp,
        0x3041
            | 0x3043
            | 0x3045
            | 0x3047
            | 0x3049
            | 0x3063
            | 0x3083
            | 0x3085
            | 0x3087
            | 0x308E
            | 0x3095
            | 0x3096
            | 0x30A1
            | 0x30A3
            | 0x30A5
            | 0x30A7
            | 0x30A9
            | 0x30C3
            | 0x30E3
            | 0x30E5
            | 0x30E7
            | 0x30EE
            | 0x30F5
            | 0x30F6
            | 0x31F0..=0x31FF
            | 0xFF67..=0xFF6F
    )
}

#[inline]
const fn is_emoji_base_cp(cp: u32) -> bool {
    matches!(
        cp,
        0x261D
            | 0x26F9
            | 0x270A..=0x270D
            | 0x1F385
            | 0x1F3C2..=0x1F3C4
            | 0x1F3C7
            | 0x1F3CA..=0x1F3CC
            | 0x1F442..=0x1F443
            | 0x1F446..=0x1F450
            | 0x1F466..=0x1F478
            | 0x1F47C
            | 0x1F481..=0x1F483
            | 0x1F485..=0x1F487
            | 0x1F4AA
            | 0x1F574..=0x1F575
            | 0x1F57A
            | 0x1F590
            | 0x1F595..=0x1F596
            | 0x1F645..=0x1F647
            | 0x1F64B..=0x1F64F
            | 0x1F6A3
            | 0x1F6B4..=0x1F6B6
            | 0x1F6C0
            | 0x1F6CC
            | 0x1F90C
            | 0x1F90F
            | 0x1F918..=0x1F91F
            | 0x1F926
            | 0x1F930..=0x1F939
            | 0x1F93C..=0x1F93E
            | 0x1F977
            | 0x1F9B5..=0x1F9B6
            | 0x1F9B8..=0x1F9B9
            | 0x1F9BB
            | 0x1F9CD..=0x1F9CF
            | 0x1F9D1..=0x1F9DD
            | 0x1FAC3..=0x1FAC5
            | 0x1FAF0..=0x1FAF8
    )
}

#[inline]
const fn is_extended_pictographic_cp(cp: u32) -> bool {
    matches!(
        cp,
        0x00A9
            | 0x00AE
            | 0x203C
            | 0x2049
            | 0x2122
            | 0x2139
            | 0x2194..=0x2199
            | 0x21A9..=0x21AA
            | 0x231A..=0x231B
            | 0x2328
            | 0x23CF
            | 0x23E9..=0x23F3
            | 0x23F8..=0x23FA
            | 0x24C2
            | 0x25AA..=0x25AB
            | 0x25B6
            | 0x25C0
            | 0x25FB..=0x25FE
            | 0x2600..=0x26FF
            | 0x2700..=0x27BF
            | 0x2934..=0x2935
            | 0x2B05..=0x2B07
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x3030
            | 0x303D
            | 0x3297
            | 0x3299
            | 0x1F000..=0x1F0FF
            | 0x1F300..=0x1F3FA
            | 0x1F400..=0x1FAFF
    )
}

#[inline]
const fn is_combining_mark_cp(cp: u32) -> bool {
    matches!(
        cp,
        0x0300..=0x034E
            | 0x0350..=0x035B
            | 0x0363..=0x036F
            | 0x0483..=0x0489
            | 0x0591..=0x05BD
            | 0x05BF
            | 0x05C1..=0x05C2
            | 0x05C4..=0x05C5
            | 0x05C7
            | 0x0610..=0x061A
            | 0x064B..=0x065F
            | 0x0670
            | 0x06D6..=0x06DC
            | 0x06DF..=0x06E4
            | 0x06E7..=0x06E8
            | 0x06EA..=0x06ED
            | 0x0900..=0x0903
            | 0x093A..=0x094F
            | 0x0951..=0x0957
            | 0x0962..=0x0963
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0x302A..=0x302F
            | 0x3099..=0x309A
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
    )
}

#[inline]
const fn is_hebrew_letter_cp(cp: u32) -> bool {
    matches!(
        cp,
        0x05D0..=0x05EA
            | 0x05EF..=0x05F2
            | 0xFB1D
            | 0xFB1F..=0xFB28
            | 0xFB2A..=0xFB36
            | 0xFB38..=0xFB3C
            | 0xFB3E
            | 0xFB40..=0xFB41
            | 0xFB43..=0xFB44
            | 0xFB46..=0xFB4F
    )
}

fn classify_lb(cp: u32) -> LineBreakClass {
    use LineBreakClass::*;

    // Surrogates
    if (0xD800..=0xDFFF).contains(&cp) {
        return SG;
    }

    // Hangul Syllables (H2 = LV, H3 = LVT)
    if (0xAC00..=0xD7A3).contains(&cp) {
        return if (cp - 0xAC00).is_multiple_of(28) {
            H2
        } else {
            H3
        };
    }

    // Hangul Jamo
    if matches!(cp, 0x1100..=0x115F | 0xA960..=0xA97C) {
        return JL;
    }
    if matches!(cp, 0x1160..=0x11A7 | 0xD7B0..=0xD7C6) {
        return JV;
    }
    if matches!(cp, 0x11A8..=0x11FF | 0xD7CB..=0xD7FB) {
        return JT;
    }

    // Regional Indicators & Emoji Modifiers/Bases
    if (0x1F1E6..=0x1F1FF).contains(&cp) {
        return RI;
    }
    if (0x1F3FB..=0x1F3FF).contains(&cp) {
        return EM;
    }
    if is_emoji_base_cp(cp) {
        return EB;
    }

    // Specific normative & punctuation classes
    match cp {
        // Mandatory / newline controls
        0x000B | 0x000C | 0x2028 | 0x2029 => return BK,
        0x000D => return CR,
        0x000A => return LF,
        0x0085 => return NL,
        0x0020 => return SP,
        0x200B => return ZW,
        0x200D => return ZWJ,
        0x2060 | 0xFEFF => return WJ,
        0xFFFC => return CB,

        // Non-breaking glue
        0x00A0
        | 0x034F
        | 0x035C..=0x0362
        | 0x0F08
        | 0x0F0C
        | 0x0F12
        | 0x180E
        | 0x2007
        | 0x2011
        | 0x202F => return GL,

        // Hyphen & B2
        0x002D => return HY,
        0x2014 => return B2,

        // Break After
        0x0009
        | 0x007C
        | 0x00AD
        | 0x058A
        | 0x05BE
        | 0x0F0B
        | 0x1400
        | 0x1680
        | 0x2000..=0x2006
        | 0x2008..=0x200A
        | 0x2010
        | 0x2012
        | 0x2013
        | 0x2027
        | 0x205F
        | 0x2E17
        | 0x3000 => return BA,

        // Break Before
        0x00B4 | 0x02C8 | 0x02CC | 0x02DF | 0x1806 | 0x1FFD => return BB,

        // Close Parenthesis (strictly ASCII `)` and `]` in UAX #14)
        0x0029 | 0x005D => return CP,

        // Open Punctuation
        0x0028 | 0x005B | 0x007B | 0x00A1 | 0x00BF | 0x201A | 0x201E | 0x2045 | 0x207D | 0x208D
        | 0x2308 | 0x230A | 0x2329 | 0x2768 | 0x276A | 0x276C | 0x276E | 0x2770 | 0x2772
        | 0x2774 | 0x27E6 | 0x27E8 | 0x27EA | 0x27EC | 0x27EE | 0x2983 | 0x2985 | 0x3008
        | 0x300A | 0x300C | 0x300E | 0x3010 | 0x3014 | 0x3016 | 0x3018 | 0x301A | 0x301D
        | 0xFE17 | 0xFE35 | 0xFE37 | 0xFE39 | 0xFE3B | 0xFE3D | 0xFE3F | 0xFE41 | 0xFE43
        | 0xFE47 | 0xFE59 | 0xFE5B | 0xFE5D | 0xFF08 | 0xFF3B | 0xFF5B | 0xFF5F | 0xFF62 => {
            return OP;
        }

        // Close Punctuation
        0x007D
        | 0x2046
        | 0x207E
        | 0x208E
        | 0x2309
        | 0x230B
        | 0x232A
        | 0x2769
        | 0x276B
        | 0x276D
        | 0x276F
        | 0x2771
        | 0x2773
        | 0x2775
        | 0x27E7
        | 0x27E9
        | 0x27EB
        | 0x27ED
        | 0x27EF
        | 0x2984
        | 0x2986
        | 0x3001
        | 0x3002
        | 0x3009
        | 0x300B
        | 0x300D
        | 0x300F
        | 0x3011
        | 0x3015
        | 0x3017
        | 0x3019
        | 0x301B
        | 0x301E
        | 0x301F
        | 0xFE10..=0xFE12
        | 0xFE18
        | 0xFE36
        | 0xFE38
        | 0xFE3A
        | 0xFE3C
        | 0xFE3E
        | 0xFE40
        | 0xFE42
        | 0xFE44
        | 0xFE48
        | 0xFE50
        | 0xFE52
        | 0xFE5A
        | 0xFE5C
        | 0xFE5E
        | 0xFF09
        | 0xFF0C
        | 0xFF0E
        | 0xFF3D
        | 0xFF5D
        | 0xFF60
        | 0xFF61
        | 0xFF63
        | 0xFF64 => return CL,

        // Exclamation / Interrogation
        0x0021
        | 0x003F
        | 0x05C6
        | 0x061E
        | 0x061F
        | 0x203C
        | 0x203D
        | 0x2047..=0x2049
        | 0xFE15..=0xFE16
        | 0xFE56..=0xFE57
        | 0xFF01
        | 0xFF1F => return EX,

        // Infix Numeric Separator
        0x002C | 0x002E | 0x003A | 0x003B | 0x037E | 0x060C | 0x061B | 0x2044 => return IS,

        // Symbols Allowing Break After
        0x002F => return SY,

        // Quotation
        0x0022 | 0x0027 | 0x00AB | 0x00BB | 0x2018 | 0x2019 | 0x201B | 0x201C | 0x201D | 0x201F
        | 0x2039 | 0x203A => return QU,

        // Inseparable
        0x2024..=0x2026 | 0xFE19 | 0xFE30 => return IN,

        // Nonstarter
        0x17D6
        | 0x3005
        | 0x301C
        | 0x303B
        | 0x303C
        | 0x309B..=0x309E
        | 0x30A0
        | 0x30FB..=0x30FE
        | 0xFE13..=0xFE14
        | 0xFE54..=0xFE55
        | 0xFF1A
        | 0xFF1B
        | 0xFF5E
        | 0xFF65
        | 0xFF70
        | 0xFF9E..=0xFF9F => return NS,

        // Prefix Numeric
        0x0024
        | 0x002B
        | 0x005C
        | 0x00A3
        | 0x00A5
        | 0x00B1
        | 0x0E3F
        | 0x20A0..=0x20CF
        | 0x2116
        | 0x2212
        | 0x2213
        | 0xFE69
        | 0xFF04
        | 0xFFE1
        | 0xFFE5
        | 0xFFE6 => return PR,

        // Postfix Numeric
        0x0025 | 0x00A2 | 0x00B0 | 0x2030..=0x2037 | 0x2103 | 0x2109 | 0xFE6A | 0xFF05 | 0xFFE0 => {
            return PO;
        }

        // Numeric
        0x0030..=0x0039
        | 0x0660..=0x0669
        | 0x06F0..=0x06F9
        | 0x0966..=0x096F
        | 0x0E50..=0x0E59
        | 0xFF10..=0xFF19 => return NU,

        // Control characters & ZWNJ -> CM
        0x0000..=0x0008
        | 0x000E..=0x001F
        | 0x007F..=0x0084
        | 0x0086..=0x009F
        | 0x200C
        | 0x200E..=0x200F
        | 0x202A..=0x202E
        | 0x2061..=0x206F => return CM,

        _ => {}
    }

    if is_combining_mark_cp(cp) {
        return CM;
    }
    if is_small_kana_cj(cp) {
        return CJ;
    }
    if is_hebrew_letter_cp(cp) {
        return HL;
    }

    // Complex-context Southeast Asian scripts
    if matches!(
        cp,
        0x0E01..=0x0E3A
            | 0x0E40..=0x0E4E
            | 0x0E80..=0x0EFF
            | 0x1000..=0x109F
            | 0x1780..=0x17FF
    ) {
        return SA;
    }

    // Ideographic (CJK, Kana, Fullwidth, Emoji)
    if matches!(
        cp,
        0x2E80..=0x2FDF
            | 0x2FF0..=0x2FFF
            | 0x3003..=0x3004
            | 0x3006..=0x3007
            | 0x3012..=0x3013
            | 0x3020..=0x3029
            | 0x3030..=0x303A
            | 0x303D..=0x3098
            | 0x309F
            | 0x30A2..=0x30FA
            | 0x30FF..=0x31EF
            | 0x3200..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xF900..=0xFAFF
            | 0xFE31..=0xFE34
            | 0xFE45..=0xFE46
            | 0xFE49..=0xFE4F
            | 0xFF02..=0xFF03
            | 0xFF06..=0xFF07
            | 0xFF0A..=0xFF0B
            | 0xFF0D
            | 0xFF0F
            | 0xFF1C..=0xFF1E
            | 0xFF20..=0xFF3A
            | 0xFF3C
            | 0xFF3E..=0xFF5A
            | 0xFF5C
            | 0xFF66
            | 0xFF71..=0xFF9D
            | 0x1F000..=0x1F1E5
            | 0x1F200..=0x1FAFF
    ) {
        return ID;
    }

    // Emoji in BMP Miscellaneous Symbols / Dingbats
    if is_extended_pictographic_cp(cp) {
        return ID;
    }

    // Ambiguous (Greek, Cyrillic, Box Drawing, Geometric Shapes, PUA, etc.)
    if matches!(
        cp,
        0x00A7..=0x00A8
            | 0x00B2..=0x00B3
            | 0x00B6..=0x00B7
            | 0x00D7
            | 0x00F7
            | 0x0370..=0x03FF
            | 0x0400..=0x0482
            | 0x048A..=0x04FF
            | 0x2015
            | 0x2190..=0x2199
            | 0x2460..=0x24FF
            | 0x2500..=0x25FF
            | 0xE000..=0xF8FF
    ) {
        return AI;
    }

    // Standard Alphabetic / Latin / Arabic / Indic / Printable ASCII symbols
    if matches!(
        cp,
        0x0023
            | 0x0026
            | 0x002A
            | 0x003C..=0x003E
            | 0x0040..=0x005A
            | 0x005E..=0x007A
            | 0x007E
            | 0x00A4
            | 0x00A6
            | 0x00A9..=0x00AA
            | 0x00AC
            | 0x00AE..=0x00AF
            | 0x00B5
            | 0x00B8..=0x00BE
            | 0x00C0..=0x00D6
            | 0x00D8..=0x00F6
            | 0x00F8..=0x02FF
            | 0x0500..=0x058F
            | 0x0600..=0x07BF
            | 0x0800..=0x0DFF
            | 0x0F00..=0x0FFF
            | 0x10A0..=0x10FF
            | 0x1200..=0x177F
            | 0x1800..=0x1FFF
            | 0x2070..=0x209F
            | 0x2100..=0x218F
            | 0x2200..=0x245F
            | 0xA500..=0xABFF
            | 0xFB00..=0xFDFF
            | 0xFE70..=0xFEFE
    ) {
        return AL;
    }

    XX
}

fn classify_wb(cp: u32) -> WordBreakClass {
    use WordBreakClass::*;

    if (0x1F1E6..=0x1F1FF).contains(&cp) {
        return RegionalIndicator;
    }

    match cp {
        0x000D => return CR,
        0x000A => return LF,
        0x000B | 0x000C | 0x0085 | 0x2028 | 0x2029 => return Newline,
        0x200D => return ZWJ,
        0x0027 => return SingleQuote,
        0x0022 => return DoubleQuote,
        0x002E | 0x2018 | 0x2019 | 0x2024 | 0xFE52 | 0xFF07 | 0xFF0E => return MidNumLet,
        0x003A | 0x00B7 | 0x0387 | 0x055F | 0x05F4 | 0x2027 | 0xFE13 | 0xFE55 | 0xFF1A => {
            return MidLetter;
        }
        0x002C | 0x003B | 0x037E | 0x0589 | 0x060C | 0x060D | 0x066C | 0x07F8 | 0x2044 | 0xFE10
        | 0xFE14 | 0xFE50 | 0xFE54 | 0xFF0C | 0xFF1B => return MidNum,
        0x005F | 0x203F | 0x2040 | 0x2054 | 0xFE33 | 0xFE34 | 0xFE4D..=0xFE4F | 0xFF3F => {
            return ExtendNumLet;
        }
        0x0020 | 0x1680 | 0x2000..=0x2006 | 0x2008..=0x200A | 0x205F | 0x3000 => {
            return WSegSpace;
        }
        0x00AD | 0x061C | 0x200E..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF => {
            return Format;
        }
        0x200C | 0x1F3FB..=0x1F3FF => return Extend,
        _ => {}
    }

    if is_combining_mark_cp(cp) {
        return Extend;
    }
    if is_hebrew_letter_cp(cp) {
        return HebrewLetter;
    }
    // Numeric digits
    if matches!(
        cp,
        0x0030..=0x0039
            | 0x0660..=0x0669
            | 0x06F0..=0x06F9
            | 0x0966..=0x096F
            | 0x0E50..=0x0E59
            | 0xFF10..=0xFF19
    ) {
        return Numeric;
    }
    // Katakana (excluding U+30FB middle dot which is MidLetter/Katakana in UAX #29)
    if matches!(
        cp,
        0x3031..=0x3035
            | 0x309B..=0x309C
            | 0x30A0..=0x30FA
            | 0x30FC..=0x30FF
            | 0x31F0..=0x31FF
            | 0xFF66..=0xFF9D
    ) {
        return Katakana;
    }
    // Hangul Syllables & Jamo are ALetter in UAX #29 so Korean eojeols stay whole words
    if is_hangul_cp(cp) {
        return ALetter;
    }
    // CJK Ideographs & Hiragana are `Other` in UAX #29 (each breaks individually)
    if is_cjk_ideograph_cp(cp) || matches!(cp, 0x3041..=0x3096 | 0x309D..=0x309F) {
        return Other;
    }
    // Latin, Greek, Cyrillic, Arabic, Armenian, Georgian, Indic, Fullwidth Latin
    if matches!(
        cp,
        0x0041..=0x005A
            | 0x0061..=0x007A
            | 0x00AA
            | 0x00B5
            | 0x00BA
            | 0x00C0..=0x00D6
            | 0x00D8..=0x00F6
            | 0x00F8..=0x02FF
            | 0x0370..=0x037D
            | 0x037F..=0x0481
            | 0x048A..=0x058F
            | 0x05F3
            | 0x0620..=0x064A
            | 0x066E..=0x066F
            | 0x0671..=0x06D5
            | 0x06E5..=0x06E6
            | 0x06EE..=0x06EF
            | 0x06FA..=0x07BF
            | 0x0904..=0x0939
            | 0x0958..=0x0961
            | 0x10A0..=0x10FF
            | 0x1E00..=0x1FFF
            | 0x2102
            | 0x2107
            | 0x210A..=0x2113
            | 0x2115
            | 0x2119..=0x211D
            | 0x2124
            | 0x2126
            | 0x2128
            | 0x212A..=0x212D
            | 0x212F..=0x2139
            | 0x213C..=0x213F
            | 0x2145..=0x2149
            | 0xFB00..=0xFB06
            | 0xFB50..=0xFDFF
            | 0xFE70..=0xFEFC
            | 0xFF21..=0xFF3A
            | 0xFF41..=0xFF5A
    ) {
        return ALetter;
    }

    Other
}

fn classify_sb(cp: u32) -> SentenceBreakClass {
    use SentenceBreakClass::*;

    match cp {
        0x000D => return CR,
        0x000A => return LF,
        0x0085 | 0x2028 | 0x2029 => return Sep,
        0x0009
        | 0x000B
        | 0x000C
        | 0x0020
        | 0x00A0
        | 0x1680
        | 0x2000..=0x200A
        | 0x202F
        | 0x205F
        | 0x3000 => return Sp,
        0x002E | 0x2024 | 0xFE52 | 0xFF0E => return ATerm,
        0x0021
        | 0x003F
        | 0x0589
        | 0x061F
        | 0x06D4
        | 0x0964..=0x0965
        | 0x203C
        | 0x203D
        | 0x2047..=0x2049
        | 0x3002
        | 0xFE56..=0xFE57
        | 0xFF01
        | 0xFF1F
        | 0xFF61 => return STerm,
        0x002C
        | 0x002D
        | 0x003A
        | 0x055D
        | 0x060C
        | 0x060D
        | 0x2013
        | 0x2014
        | 0x3001
        | 0xFE10..=0xFE11
        | 0xFE13
        | 0xFE31..=0xFE32
        | 0xFE50..=0xFE51
        | 0xFE55
        | 0xFE58
        | 0xFE63
        | 0xFF0C
        | 0xFF0D
        | 0xFF1A
        | 0xFF64 => return SContinue,
        0x0022
        | 0x0027..=0x0029
        | 0x005B
        | 0x005D
        | 0x007B
        | 0x007D
        | 0x00AB
        | 0x00BB
        | 0x2018..=0x201F
        | 0x2039..=0x203A
        | 0x3008..=0x3011
        | 0x3014..=0x301B
        | 0x301D..=0x301F
        | 0xFF08..=0xFF09
        | 0xFF3B
        | 0xFF3D
        | 0xFF5B
        | 0xFF5D
        | 0xFF62..=0xFF63 => return Close,
        0x00AD | 0x061C | 0x200E..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F | 0xFEFF => {
            return Format;
        }
        0x200C | 0x200D | 0x1F3FB..=0x1F3FF => return Extend,
        _ => {}
    }

    if is_combining_mark_cp(cp) {
        return Extend;
    }
    if matches!(
        cp,
        0x0030..=0x0039
            | 0x0660..=0x0669
            | 0x06F0..=0x06F9
            | 0x0966..=0x096F
            | 0xFF10..=0xFF19
    ) {
        return Numeric;
    }
    if matches!(
        cp,
        0x0041..=0x005A
            | 0x00C0..=0x00D6
            | 0x00D8..=0x00DE
            | 0x0391..=0x03A9
            | 0x0410..=0x042F
            | 0xFF21..=0xFF3A
    ) {
        return Upper;
    }
    if matches!(
        cp,
        0x0061..=0x007A
            | 0x00DF..=0x00F6
            | 0x00F8..=0x00FF
            | 0x03B1..=0x03C9
            | 0x0430..=0x044F
            | 0xFF41..=0xFF5A
    ) {
        return Lower;
    }
    // Check `char::is_uppercase` / `char::is_lowercase` for Latin Extended
    if (0x0100..=0x02AF).contains(&cp)
        && let Some(c) = char::from_u32(cp)
    {
        if c.is_uppercase() {
            return Upper;
        }
        if c.is_lowercase() {
            return Lower;
        }
        if c.is_alphabetic() {
            return OLetter;
        }
    }
    if is_hangul_cp(cp)
        || is_cjk_ideograph_cp(cp)
        || is_hebrew_letter_cp(cp)
        || matches!(
            cp,
            0x0620..=0x064A
                | 0x0671..=0x06D3
                | 0x0E01..=0x0E30
                | 0x3041..=0x3096
                | 0x30A1..=0x30FA
                | 0xFF66..=0xFF9D
        )
    {
        return OLetter;
    }

    Other
}

fn classify_eaw(cp: u32) -> EastAsianWidth {
    use EastAsianWidth::*;

    match cp {
        0x0020..=0x007E | 0x00A2..=0x00A3 | 0x00A5..=0x00A6 | 0x00AC | 0x00AF | 0x27E6..=0x27ED => {
            Narrow
        }
        0x3000 | 0xFF01..=0xFF60 | 0xFFE0..=0xFFE6 => Fullwidth,
        0x20A9
        | 0xFF61..=0xFFBE
        | 0xFFC2..=0xFFC7
        | 0xFFCA..=0xFFCF
        | 0xFFD2..=0xFFD7
        | 0xFFDA..=0xFFDC
        | 0xFFE8..=0xFFEE => Halfwidth,
        0x1100..=0x115F
        | 0x231A..=0x231B
        | 0x2329..=0x232A
        | 0x23E9..=0x23EC
        | 0x23F0
        | 0x23F3
        | 0x25FD..=0x25FE
        | 0x2614..=0x2615
        | 0x2648..=0x2653
        | 0x267F
        | 0x2693
        | 0x26A1
        | 0x26AA..=0x26AB
        | 0x26BD..=0x26BE
        | 0x26C4..=0x26C5
        | 0x26CE
        | 0x26D4
        | 0x26EA
        | 0x26F2..=0x26F3
        | 0x26F5
        | 0x26FA
        | 0x26FD
        | 0x2705
        | 0x270A..=0x270B
        | 0x2728
        | 0x274C
        | 0x274E
        | 0x2753..=0x2755
        | 0x2757
        | 0x2795..=0x2797
        | 0x27B0
        | 0x27BF
        | 0x2B1B..=0x2B1C
        | 0x2B50
        | 0x2B55
        | 0x2E80..=0x2FDF
        | 0x2FF0..=0x2FFF
        | 0x3001..=0x303E
        | 0x3041..=0x3096
        | 0x3099..=0x30FF
        | 0x3105..=0x312F
        | 0x3131..=0x318E
        | 0x3190..=0x31E3
        | 0x31F0..=0x321E
        | 0x3220..=0x3247
        | 0x3250..=0x4DBF
        | 0x4E00..=0xA48C
        | 0xA490..=0xA4C6
        | 0xA960..=0xA97C
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE19
        | 0xFE30..=0xFE6B
        | 0x1F1E6..=0x1F1FF
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F6FF
        | 0x1F900..=0x1FAFF => Wide,
        0x00A1
        | 0x00A4
        | 0x00A7..=0x00A8
        | 0x00AA
        | 0x00AD..=0x00AE
        | 0x00B0..=0x00B4
        | 0x00B6..=0x00BA
        | 0x00BC..=0x00BF
        | 0x00D7
        | 0x00F7
        | 0x0391..=0x03C9
        | 0x0401..=0x0451
        | 0x2010
        | 0x2013..=0x2016
        | 0x2018..=0x2019
        | 0x201C..=0x201D
        | 0x2020..=0x2022
        | 0x2024..=0x2027
        | 0x2030
        | 0x2032..=0x2033
        | 0x2035
        | 0x203B
        | 0x203E
        | 0x20AC
        | 0x2103
        | 0x2109
        | 0x2190..=0x2199
        | 0x2460..=0x24FF
        | 0x2500..=0x25FC
        | 0xE000..=0xF8FF => Ambiguous,
        _ => Neutral,
    }
}

fn classify_cjk_punct(cp: u32) -> CjkPunctClass {
    use CjkPunctClass::*;

    match cp {
        // Full-width opening brackets & quotes
        0x3008 // 〈
        | 0x300A // 《
        | 0x300C // 「
        | 0x300E // 『
        | 0x3010 // 【
        | 0x3014 // 〔
        | 0x3016 // 〖
        | 0x3018 // 〘
        | 0x301A // 〚
        | 0x301D // 〝
        | 0xFF08 // （
        | 0xFF3B // ［
        | 0xFF5B // ｛
        | 0xFF5F // ｟
        | 0x2018 // ‘
        | 0x201C // “
        => Open,

        // Full-width closing brackets & quotes
        0x3009 // 〉
        | 0x300B // 》
        | 0x300D // 」
        | 0x300F // 』
        | 0x3011 // 】
        | 0x3015 // 〕
        | 0x3017 // 〗
        | 0x3019 // 〙
        | 0x301B // 〛
        | 0x301E // 〞
        | 0x301F // 〟
        | 0xFF09 // ）
        | 0xFF3D // ］
        | 0xFF5D // ｝
        | 0xFF60 // ｠
        | 0x2019 // ’
        | 0x201D // ”
        => Close,

        // Full-width full stops
        0x3002 // 。
        | 0xFF0E // ．
        | 0xFF61 // ｡
        => FullStop,

        // Full-width commas
        0x3001 // 、
        | 0xFF0C // ，
        | 0xFF64 // ､
        => Comma,

        // Middle dots & centered colons/semicolons
        0x00B7 // ·
        | 0x30FB // ・
        | 0xFF1A // ：
        | 0xFF1B // ；
        | 0xFF65 // ･
        => MiddleDot,

        // Inseparable dashes, ellipses, waves
        0x2014 // —
        | 0x2015 // ―
        | 0x2025 // ‥
        | 0x2026 // …
        | 0x301C // 〜
        | 0xFF5E // ～
        => Inseparable,

        _ => None,
    }
}
