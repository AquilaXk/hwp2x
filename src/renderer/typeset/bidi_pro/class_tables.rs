//! Compact Bit-Packed Unicode UAX #9 `BidiClass` Tables, Paired-Bracket (`BidiBrackets`)
//! Table, and Exact Glyph Mirroring (`BidiMirroring`) Table.
//!
//! # Memory Architecture
//! - **5-bit Packed BMP Slabs**: Each 256-codepoint BMP page is packed at 5 bits per
//!   codepoint (`256 × 5 / 8 = 160` bytes per slab), deduplicated across uniform `L`, `ON`,
//!   `AL`, and `NSM` pages via a 256-byte page index (`BMP_PAGE_INDEX`). Every BMP lookup
//!   is strictly `O(1)` with zero heap allocation and ~7 KB total footprint.
//! - **Supplementary Planes (`U+10000..=U+10FFFF`)**: Sorted compact range table queried
//!   by binary search covering RTL historic & modern scripts (Imperial Aramaic, Phoenician,
//!   Kharoshthi, Old South/North Arabian, Manichaean, Avestan, Pahlavi, Old Turkic, Old
//!   Hungarian, Hanifi Rohingya, Yezidi, Chorasmian, Sogdian, Adlam, Mende Kikakui, Arabic
//!   Mathematical Alphabetic Symbols, Rumi/Indic/Ottoman Siyaq numerals), mathematical
//!   alphanumerics, emoticons/pictographs, variation selectors supplement, and tag controls.
//! - **Paired Brackets (`BidiBrackets.txt`)**: Sorted table of open/close bracket pairs
//!   with canonical equivalence mapping (`U+2329`/`U+3008`, `U+232A`/`U+3009`) per UAX #9 N0.
//! - **Mirroring (`BidiMirroring.txt`)**: Comprehensive sorted table of exact bidirectional
//!   mirrored glyph pairs covering ASCII, Latin guillemets, Hebrew/Arabic ornate marks,
//!   mathematical operators and delimiters, and CJK/fullwidth/small-form brackets.

use super::BidiClass;
use serde::{Deserialize, Serialize};

/// Number of codepoints encoded in one bit-packed BMP slab.
pub const SLAB_CODEPOINTS: usize = 256;

/// Byte length of one 5-bit-packed 256-codepoint slab (`256 * 5 / 8 = 160`).
pub const SLAB_BYTES: usize = 160;

/// Number of 256-codepoint pages in the Basic Multilingual Plane (`U+0000..=U+FFFF`).
pub const BMP_PAGE_COUNT: usize = 256;

/// Pack a single 5-bit [`BidiClass`] value into a 160-byte slab at codepoint `offset` (`0..256`).
#[inline]
pub const fn pack_5bit_entry(slab: &mut [u8; SLAB_BYTES], offset: usize, class: BidiClass) {
    let val = class.to_u8() & 0x1F;
    let bit_pos = offset * 5;
    let byte_idx = bit_pos >> 3;
    let bit_shift = bit_pos & 7;
    let lo_mask = 0x1Fu8 << bit_shift;
    slab[byte_idx] = (slab[byte_idx] & !lo_mask) | (val << bit_shift);
    if bit_shift > 3 {
        let hi_shift = 8 - bit_shift;
        let hi_mask = 0x1Fu8 >> hi_shift;
        slab[byte_idx + 1] = (slab[byte_idx + 1] & !hi_mask) | (val >> hi_shift);
    }
}

/// Unpack a single 5-bit [`BidiClass`] value from a 160-byte slab at codepoint `offset` (`0..256`).
#[inline]
pub const fn unpack_5bit_entry(slab: &[u8; SLAB_BYTES], offset: usize) -> BidiClass {
    let bit_pos = offset * 5;
    let byte_idx = bit_pos >> 3;
    let bit_shift = bit_pos & 7;
    let lo = slab[byte_idx] >> bit_shift;
    let raw = if bit_shift > 3 {
        let hi = slab[byte_idx + 1] << (8 - bit_shift);
        (lo | hi) & 0x1F
    } else {
        lo & 0x1F
    };
    BidiClass::from_u8(raw)
}

/// Build a uniform 160-byte slab where all 256 entries share `class`.
const fn build_uniform_slab(class: BidiClass) -> [u8; SLAB_BYTES] {
    let mut slab = [0u8; SLAB_BYTES];
    let mut i = 0usize;
    while i < SLAB_CODEPOINTS {
        pack_5bit_entry(&mut slab, i, class);
        i += 1;
    }
    slab
}

/// Build a 160-byte packed slab for BMP page `page` (`0x00..=0xFF`).
const fn build_bmp_page_slab(page: u8) -> [u8; SLAB_BYTES] {
    let mut slab = [0u8; SLAB_BYTES];
    let base = (page as u32) << 8;
    let mut i = 0usize;
    while i < SLAB_CODEPOINTS {
        let class = classify_bmp_codepoint(base | (i as u32));
        pack_5bit_entry(&mut slab, i, class);
        i += 1;
    }
    slab
}

// ============================================================================
// Compile-Time BMP Codepoint Classifier (Unicode UAX #9 DerivedBidiClass)
// ============================================================================

/// Exact UAX #9 `Bidi_Class` classification for BMP codepoints (`0x0000..=0xFFFF`).
///
/// Evaluated at compile time to populate the compact 5-bit packed slabs.
const fn classify_bmp_codepoint(cp: u32) -> BidiClass {
    match cp {
        // --------------------------------------------------------------------
        // Page 0x00: Basic Latin (ASCII) + Latin-1 Supplement
        // --------------------------------------------------------------------
        0x0000..=0x0008 | 0x000E..=0x001B | 0x007F => BidiClass::BN,
        0x0009 | 0x000B | 0x001F => BidiClass::S,
        0x000A | 0x000D | 0x001C..=0x001E => BidiClass::B,
        0x000C | 0x0020 => BidiClass::WS,
        0x0021..=0x0022 | 0x0026..=0x002A | 0x003B..=0x0040 | 0x005B..=0x0060 | 0x007B..=0x007E => {
            BidiClass::ON
        }
        0x0023..=0x0025 => BidiClass::ET,
        0x002B | 0x002D => BidiClass::ES,
        0x002C | 0x002E..=0x002F | 0x003A => BidiClass::CS,
        0x0030..=0x0039 => BidiClass::EN,
        0x0041..=0x005A | 0x0061..=0x007A => BidiClass::L,
        0x0080..=0x0084 | 0x0086..=0x009F | 0x00AD => BidiClass::BN,
        0x0085 => BidiClass::B,
        0x00A0 => BidiClass::CS,
        0x00A1
        | 0x00A6..=0x00A9
        | 0x00AB..=0x00AC
        | 0x00AE..=0x00AF
        | 0x00B4
        | 0x00B6..=0x00B8
        | 0x00BB..=0x00BF
        | 0x00D7
        | 0x00F7 => BidiClass::ON,
        0x00A2..=0x00A5 | 0x00B0..=0x00B1 => BidiClass::ET,
        0x00B2..=0x00B3 | 0x00B9 => BidiClass::EN,
        0x00AA | 0x00B5 | 0x00BA | 0x00C0..=0x00D6 | 0x00D8..=0x00F6 | 0x00F8..=0x00FF => {
            BidiClass::L
        }

        // --------------------------------------------------------------------
        // Pages 0x01..=0x02: Latin Extended-A/B, IPA, Spacing Modifiers
        // --------------------------------------------------------------------
        0x02B9..=0x02BA | 0x02C2..=0x02CF | 0x02D2..=0x02DF | 0x02E5..=0x02ED | 0x02EF..=0x02FF => {
            BidiClass::ON
        }
        0x0100..=0x02FF => BidiClass::L,

        // --------------------------------------------------------------------
        // Page 0x03: Combining Diacritical Marks + Greek & Coptic
        // --------------------------------------------------------------------
        0x0300..=0x036F => BidiClass::NSM,
        0x0374..=0x0375 | 0x037E | 0x0384..=0x0385 | 0x0387 | 0x03F6 => BidiClass::ON,
        0x0370..=0x03FF => BidiClass::L,

        // --------------------------------------------------------------------
        // Page 0x04: Cyrillic
        // --------------------------------------------------------------------
        0x0483..=0x0489 => BidiClass::NSM,
        0x0400..=0x04FF => BidiClass::L,

        // --------------------------------------------------------------------
        // Page 0x05: Cyrillic Supplement, Armenian, Hebrew (0x0590..=0x05FF)
        // --------------------------------------------------------------------
        0x058A | 0x058D..=0x058E => BidiClass::ON,
        0x058F => BidiClass::ET, // Armenian Dram Sign
        0x0500..=0x058F => BidiClass::L,
        0x0591..=0x05BD | 0x05BF | 0x05C1..=0x05C2 | 0x05C4..=0x05C5 | 0x05C7 => BidiClass::NSM,
        0x0590..=0x05FF => BidiClass::R,

        // --------------------------------------------------------------------
        // Page 0x06: Arabic (0x0600..=0x06FF)
        // --------------------------------------------------------------------
        0x0600..=0x0605 | 0x0660..=0x0669 | 0x066B..=0x066C | 0x06DD => BidiClass::AN,
        0x0606..=0x0607 | 0x060E..=0x060F | 0x06DE | 0x06E9 => BidiClass::ON,
        0x0609..=0x060A | 0x066A => BidiClass::ET,
        0x060C => BidiClass::CS,
        0x0610..=0x061A
        | 0x064B..=0x065F
        | 0x0670
        | 0x06D6..=0x06DC
        | 0x06DF..=0x06E4
        | 0x06E7..=0x06E8
        | 0x06EA..=0x06ED => BidiClass::NSM,
        0x06F0..=0x06F9 => BidiClass::EN,
        0x0608 | 0x060B | 0x060D | 0x061B..=0x06FF => BidiClass::AL,

        // --------------------------------------------------------------------
        // Page 0x07: Syriac, Arabic Supplement, Thaana, N'Ko
        // --------------------------------------------------------------------
        0x0711 | 0x0730..=0x074A => BidiClass::NSM,
        0x0700..=0x077F => BidiClass::AL,
        0x07A6..=0x07B0 => BidiClass::NSM,
        0x0780..=0x07BF => BidiClass::AL,
        0x07EB..=0x07F3 | 0x07FD => BidiClass::NSM,
        0x07F6..=0x07F9 => BidiClass::ON,
        0x07C0..=0x07FF => BidiClass::R,

        // --------------------------------------------------------------------
        // Page 0x08: Samaritan, Mandaic, Syriac Supp, Arabic Ext-B, Arabic Ext-A
        // --------------------------------------------------------------------
        0x0816..=0x0819 | 0x081B..=0x0823 | 0x0825..=0x0827 | 0x0829..=0x082D => BidiClass::NSM,
        0x0800..=0x083F => BidiClass::R,
        0x0859..=0x085B => BidiClass::NSM,
        0x0840..=0x085F => BidiClass::R,
        0x0860..=0x086F => BidiClass::AL,
        0x0890..=0x0891 | 0x08E2 => BidiClass::AN,
        0x0897..=0x089F | 0x08CA..=0x08E1 | 0x08E3..=0x08FF => BidiClass::NSM,
        0x0870..=0x08FF => BidiClass::AL,

        // --------------------------------------------------------------------
        // Pages 0x09..=0x0F: Indic, Thai, Lao, Tibetan
        // --------------------------------------------------------------------
        0x0900..=0x0902
        | 0x093A
        | 0x093C
        | 0x0941..=0x0948
        | 0x094D
        | 0x0951..=0x0957
        | 0x0962..=0x0963
        | 0x0981
        | 0x09BC
        | 0x09C1..=0x09C4
        | 0x09CD
        | 0x09E2..=0x09E3
        | 0x09FE => BidiClass::NSM,
        0x09F2..=0x09F3 | 0x09FB => BidiClass::ET,
        0x0A01..=0x0A02
        | 0x0A3C
        | 0x0A41..=0x0A42
        | 0x0A47..=0x0A48
        | 0x0A4B..=0x0A4D
        | 0x0A51
        | 0x0A70..=0x0A71
        | 0x0A75
        | 0x0A81..=0x0A82
        | 0x0ABC
        | 0x0AC1..=0x0AC5
        | 0x0AC7..=0x0AC8
        | 0x0ACD
        | 0x0AE2..=0x0AE3
        | 0x0AFA..=0x0AFF => BidiClass::NSM,
        0x0AF1 => BidiClass::ET,
        0x0B01
        | 0x0B3C
        | 0x0B3F
        | 0x0B41..=0x0B44
        | 0x0B4D
        | 0x0B55..=0x0B56
        | 0x0B62..=0x0B63
        | 0x0B82
        | 0x0BC0
        | 0x0BCD => BidiClass::NSM,
        0x0BF3..=0x0BF8 | 0x0BFA => BidiClass::ON,
        0x0BF9 => BidiClass::ET,
        0x0C00
        | 0x0C04
        | 0x0C3C
        | 0x0C3E..=0x0C40
        | 0x0C46..=0x0C48
        | 0x0C4A..=0x0C4D
        | 0x0C55..=0x0C56
        | 0x0C62..=0x0C63
        | 0x0C81
        | 0x0CBC
        | 0x0CCC..=0x0CCD
        | 0x0CE2..=0x0CE3 => BidiClass::NSM,
        0x0C78..=0x0C7E => BidiClass::ON,
        0x0D00..=0x0D01
        | 0x0D3B..=0x0D3C
        | 0x0D41..=0x0D44
        | 0x0D4D
        | 0x0D62..=0x0D63
        | 0x0D81
        | 0x0DCA
        | 0x0DD2..=0x0DD4
        | 0x0DD6 => BidiClass::NSM,
        0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x0EB1 | 0x0EB4..=0x0EBC | 0x0EC8..=0x0ECE => {
            BidiClass::NSM
        }
        0x0E3F => BidiClass::ET, // Thai Baht
        0x0F18..=0x0F19
        | 0x0F35
        | 0x0F37
        | 0x0F39
        | 0x0F71..=0x0F7E
        | 0x0F80..=0x0F84
        | 0x0F86..=0x0F87
        | 0x0F8D..=0x0F97
        | 0x0F99..=0x0FBC
        | 0x0FC6 => BidiClass::NSM,
        0x0F3A..=0x0F3D => BidiClass::ON,

        // --------------------------------------------------------------------
        // Pages 0x10..=0x1F: Myanmar, Georgian, Hangul Jamo, Khmer, Mongolian, etc.
        // --------------------------------------------------------------------
        0x102D..=0x1030
        | 0x1032..=0x1037
        | 0x1039..=0x103A
        | 0x103D..=0x103E
        | 0x1058..=0x1059
        | 0x105E..=0x1060
        | 0x1071..=0x1074
        | 0x1082
        | 0x1085..=0x1086
        | 0x108D
        | 0x109D => BidiClass::NSM,
        0x135D..=0x135F | 0x1390..=0x1399 => BidiClass::ON,
        0x1400 => BidiClass::ON,
        0x1680 => BidiClass::WS,
        0x169B..=0x169C => BidiClass::ON,
        0x1712..=0x1714
        | 0x1732..=0x1733
        | 0x1752..=0x1753
        | 0x1772..=0x1773
        | 0x17B4..=0x17B5
        | 0x17B7..=0x17BD
        | 0x17C6
        | 0x17C9..=0x17D3
        | 0x17DD => BidiClass::NSM,
        0x17DB => BidiClass::ET,
        0x17F0..=0x17F9 => BidiClass::ON,
        0x1800..=0x180A | 0x180E => BidiClass::ON, // Mongolian punctuation/MVS
        0x180B..=0x180D | 0x180F | 0x1885..=0x1886 | 0x18A9 => BidiClass::NSM,
        0x1920..=0x1922
        | 0x1927..=0x1928
        | 0x1932
        | 0x1939..=0x193B
        | 0x1A17..=0x1A18
        | 0x1A1B
        | 0x1A56
        | 0x1A58..=0x1A5E
        | 0x1A60
        | 0x1A62
        | 0x1A65..=0x1A6C
        | 0x1A73..=0x1A7C
        | 0x1A7F
        | 0x1AB0..=0x1AFF
        | 0x1B00..=0x1B03
        | 0x1B34
        | 0x1B36..=0x1B3A
        | 0x1B3C
        | 0x1B42
        | 0x1B6B..=0x1B73
        | 0x1B80..=0x1B81
        | 0x1BA2..=0x1BA5
        | 0x1BA8..=0x1BA9
        | 0x1BAB..=0x1BAD
        | 0x1BE6
        | 0x1BE8..=0x1BE9
        | 0x1BED
        | 0x1BEF..=0x1BF1
        | 0x1C2C..=0x1C33
        | 0x1C36..=0x1C37
        | 0x1CD0..=0x1CD2
        | 0x1CD4..=0x1CE0
        | 0x1CE2..=0x1CE8
        | 0x1CED
        | 0x1CF4
        | 0x1CF8..=0x1CF9
        | 0x1DC0..=0x1DFF => BidiClass::NSM,
        0x1940 | 0x1944..=0x1945 | 0x19DE..=0x19FF => BidiClass::ON,
        0x1FBD
        | 0x1FBF..=0x1FC1
        | 0x1FCD..=0x1FCF
        | 0x1FDD..=0x1FDF
        | 0x1FED..=0x1FEF
        | 0x1FFD..=0x1FFE => BidiClass::ON,

        // --------------------------------------------------------------------
        // Page 0x20: General Punctuation, Superscripts, Currency, Combining Symbols
        // --------------------------------------------------------------------
        0x2000..=0x200A | 0x2028 | 0x205F => BidiClass::WS,
        0x200B..=0x200D | 0x2060..=0x2064 | 0x206A..=0x206F => BidiClass::BN,
        0x200E => BidiClass::L, // LRM
        0x200F => BidiClass::R, // RLM
        0x2029 => BidiClass::B, // Paragraph Separator
        0x202A => BidiClass::LRE,
        0x202B => BidiClass::RLE,
        0x202C => BidiClass::PDF,
        0x202D => BidiClass::LRO,
        0x202E => BidiClass::RLO,
        0x202F | 0x2044 => BidiClass::CS,
        0x2030..=0x2034 => BidiClass::ET,
        0x2066 => BidiClass::LRI,
        0x2067 => BidiClass::RLI,
        0x2068 => BidiClass::FSI,
        0x2069 => BidiClass::PDI,
        0x2070 | 0x2074..=0x2079 | 0x2080..=0x2089 => BidiClass::EN,
        0x2071 | 0x207F | 0x2090..=0x209C => BidiClass::L,
        0x207A..=0x207B | 0x208A..=0x208B => BidiClass::ES,
        0x20A0..=0x20CF => BidiClass::ET, // Currency Symbols (₩, €, ₹, etc.)
        0x20D0..=0x20FF => BidiClass::NSM, // Combining Diacritical Marks for Symbols
        0x2010..=0x209F => BidiClass::ON,

        // --------------------------------------------------------------------
        // Page 0x21: Letterlike Symbols, Number Forms, Arrows
        // --------------------------------------------------------------------
        0x2102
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
        | 0x214E
        | 0x2160..=0x2188 => BidiClass::L,
        0x2100..=0x21FF => BidiClass::ON,

        // --------------------------------------------------------------------
        // Page 0x22: Mathematical Operators
        // --------------------------------------------------------------------
        0x2212 => BidiClass::ES, // Minus Sign
        0x2213 => BidiClass::ET, // Minus-or-Plus Sign
        0x2200..=0x22FF => BidiClass::ON,

        // --------------------------------------------------------------------
        // Page 0x23: Miscellaneous Technical
        // --------------------------------------------------------------------
        0x2336..=0x237A | 0x2395 => BidiClass::L,
        0x2300..=0x23FF => BidiClass::ON,

        // --------------------------------------------------------------------
        // Page 0x24: Control Pictures, OCR, Enclosed Alphanumerics
        // --------------------------------------------------------------------
        0x2488..=0x249B => BidiClass::EN,
        0x249C..=0x24E9 => BidiClass::L,
        0x2400..=0x24FF => BidiClass::ON,

        // --------------------------------------------------------------------
        // Pages 0x25..=0x27: Box Drawing, Geometric Shapes, Misc Symbols, Dingbats, Math-A
        // --------------------------------------------------------------------
        0x2500..=0x27FF => BidiClass::ON,

        // --------------------------------------------------------------------
        // Page 0x28: Braille Patterns (UAX #9: all L)
        // --------------------------------------------------------------------
        0x2800..=0x28FF => BidiClass::L,

        // --------------------------------------------------------------------
        // Pages 0x29..=0x2B: Supplemental Arrows-B, Misc Math-B, Supplemental Math, Misc Symbols
        // --------------------------------------------------------------------
        0x2900..=0x2BFF => BidiClass::ON,

        // --------------------------------------------------------------------
        // Pages 0x2C..=0x2F: Glagolitic, Latin Ext-C, Coptic, Tifinagh, Supplemental Punctuation, CJK Radicals
        // --------------------------------------------------------------------
        0x2CEF..=0x2CF1 | 0x2D7F | 0x2DE0..=0x2DFF => BidiClass::NSM,
        0x2CF9..=0x2CFF | 0x2E00..=0x2EFF | 0x2F00..=0x2FFF => BidiClass::ON,
        0x2C00..=0x2DFF => BidiClass::L,

        // --------------------------------------------------------------------
        // Page 0x30: CJK Symbols and Punctuation, Hiragana, Katakana
        // --------------------------------------------------------------------
        0x3000 => BidiClass::WS, // Ideographic Space
        0x3001..=0x3004 | 0x3008..=0x3020 | 0x3030 | 0x3036..=0x3037 | 0x303D..=0x303F => {
            BidiClass::ON
        }
        0x302A..=0x302D | 0x3099..=0x309A => BidiClass::NSM,
        0x309B..=0x309C | 0x30A0 | 0x30FB => BidiClass::ON,
        0x3005..=0x30FF => BidiClass::L,

        // --------------------------------------------------------------------
        // Pages 0x31..=0x33: Bopomofo, Hangul Compat Jamo, CJK Strokes, Enclosed CJK, CJK Compat
        // --------------------------------------------------------------------
        0x31C0..=0x31EF => BidiClass::ON,
        0x321D..=0x321E | 0x3250..=0x325F | 0x327C..=0x327E | 0x32B1..=0x32BF | 0x32CC..=0x32CF => {
            BidiClass::ON
        }
        0x3377..=0x337A | 0x33DE..=0x33DF | 0x33FF => BidiClass::ON,
        0x3100..=0x33FF => BidiClass::L,

        // --------------------------------------------------------------------
        // Pages 0x4D: Yijing Hexagram Symbols (0x4DC0..=0x4DFF = ON)
        // --------------------------------------------------------------------
        0x4DC0..=0x4DFF => BidiClass::ON,

        // --------------------------------------------------------------------
        // Pages 0xA4..=0xAB: Yi Radicals, Modifier Tone, Latin Ext-D, Combining marks
        // --------------------------------------------------------------------
        0xA490..=0xA4CF | 0xA60D..=0xA60F | 0xA673 | 0xA67E..=0xA67F | 0xA700..=0xA721 | 0xA788 => {
            BidiClass::ON
        }
        0xA66F..=0xA672
        | 0xA674..=0xA67D
        | 0xA69E..=0xA69F
        | 0xA6F0..=0xA6F1
        | 0xA802
        | 0xA806
        | 0xA80B
        | 0xA825..=0xA826
        | 0xA82C
        | 0xA8C4..=0xA8C5
        | 0xA8E0..=0xA8F1
        | 0xA8FF
        | 0xA926..=0xA92D
        | 0xA947..=0xA951
        | 0xA980..=0xA982
        | 0xA9B3
        | 0xA9B6..=0xA9B9
        | 0xA9BC..=0xA9BD
        | 0xA9E5
        | 0xAA29..=0xAA2E
        | 0xAA31..=0xAA32
        | 0xAA35..=0xAA36
        | 0xAA43
        | 0xAA4C
        | 0xAA7C
        | 0xAAB0
        | 0xAAB2..=0xAAB4
        | 0xAAB7..=0xAAB8
        | 0xAABE..=0xAABF
        | 0xAAC1
        | 0xAAEC..=0xAAED
        | 0xAAF6
        | 0xABE5
        | 0xABE8
        | 0xABED => BidiClass::NSM,
        0xA838..=0xA839 => BidiClass::ET,
        0xA828..=0xA82B | 0xA874..=0xA877 | 0xAB6A..=0xAB6B => BidiClass::ON,

        // --------------------------------------------------------------------
        // Page 0xFB: Alphabetic Presentation Forms (Hebrew) + Arabic Presentation Forms-A
        // --------------------------------------------------------------------
        0xFB00..=0xFB17 => BidiClass::L,
        0xFB1E => BidiClass::NSM,
        0xFB29 => BidiClass::ES, // Hebrew Alternative Plus Sign
        0xFB1D..=0xFB4F => BidiClass::R,
        0xFB50..=0xFBFF => BidiClass::AL,

        // --------------------------------------------------------------------
        // Page 0xFC: Arabic Presentation Forms-A (all AL)
        // --------------------------------------------------------------------
        0xFC00..=0xFCFF => BidiClass::AL,

        // --------------------------------------------------------------------
        // Page 0xFD: Arabic Presentation Forms-A tail (including ornate parentheses)
        // --------------------------------------------------------------------
        0xFD3E..=0xFD3F | 0xFDCF | 0xFDFD..=0xFDFF => BidiClass::ON,
        0xFD00..=0xFDFF => BidiClass::AL,

        // --------------------------------------------------------------------
        // Page 0xFE: Variation Selectors, Vertical Forms, Half Marks, Small Forms, Arabic PF-B
        // --------------------------------------------------------------------
        0xFE00..=0xFE0F | 0xFE20..=0xFE2F => BidiClass::NSM,
        0xFE10..=0xFE1F | 0xFE30..=0xFE4F => BidiClass::ON,
        0xFE50 | 0xFE52 | 0xFE55 => BidiClass::CS,
        0xFE51 | 0xFE54 | 0xFE56..=0xFE5E | 0xFE60..=0xFE61 | 0xFE64..=0xFE66 | 0xFE68 | 0xFE6B => {
            BidiClass::ON
        }
        0xFE5F | 0xFE69..=0xFE6A => BidiClass::ET,
        0xFE62..=0xFE63 => BidiClass::ES,
        0xFEFF => BidiClass::BN, // BOM / ZWNBSP
        0xFE70..=0xFEFE => BidiClass::AL,
        0xFE53 | 0xFE67 | 0xFE6C..=0xFE6F => BidiClass::L,

        // --------------------------------------------------------------------
        // Page 0xFF: Halfwidth and Fullwidth Forms + Specials
        // --------------------------------------------------------------------
        0xFF01..=0xFF02
        | 0xFF06..=0xFF0A
        | 0xFF1B..=0xFF20
        | 0xFF3B..=0xFF40
        | 0xFF5B..=0xFF65
        | 0xFFE2..=0xFFE4
        | 0xFFE8..=0xFFEE
        | 0xFFF9..=0xFFFD => BidiClass::ON,
        0xFF03..=0xFF05 | 0xFFE0..=0xFFE1 | 0xFFE5..=0xFFE6 => BidiClass::ET,
        0xFF0B | 0xFF0D => BidiClass::ES,
        0xFF0C | 0xFF0E..=0xFF0F | 0xFF1A => BidiClass::CS,
        0xFF10..=0xFF19 => BidiClass::EN,
        0xFF00
        | 0xFF21..=0xFF3A
        | 0xFF41..=0xFF5A
        | 0xFF66..=0xFFDF
        | 0xFFE7
        | 0xFFEF..=0xFFF8
        | 0xFFFE..=0xFFFF => BidiClass::L,

        // Default for all remaining BMP codepoints (Hangul Syllables, CJK Unified Ideographs,
        // Hangul Jamo, Kana, Latin Ext, etc.): Strong Left-to-Right (`L`).
        _ => BidiClass::L,
    }
}

// ============================================================================
// Deduplicated Bit-Packed Slab Bank & 256-Byte Page Index
// ============================================================================

/// Slab index constants into [`PACKED_BMP_SLABS`].
const SLAB_ALL_L: u8 = 0;
const SLAB_ALL_ON: u8 = 1;
const SLAB_ALL_AL: u8 = 2;
const SLAB_PAGE_00: u8 = 3;
const SLAB_PAGE_02: u8 = 4;
const SLAB_PAGE_03: u8 = 5;
const SLAB_PAGE_04: u8 = 6;
const SLAB_PAGE_05: u8 = 7;
const SLAB_PAGE_06: u8 = 8;
const SLAB_PAGE_07: u8 = 9;
const SLAB_PAGE_08: u8 = 10;
const SLAB_PAGE_09: u8 = 11;
const SLAB_PAGE_0A: u8 = 12;
const SLAB_PAGE_0B: u8 = 13;
const SLAB_PAGE_0C: u8 = 14;
const SLAB_PAGE_0D: u8 = 15;
const SLAB_PAGE_0E: u8 = 16;
const SLAB_PAGE_0F: u8 = 17;
const SLAB_PAGE_10: u8 = 18;
const SLAB_PAGE_13: u8 = 19;
const SLAB_PAGE_14: u8 = 20;
const SLAB_PAGE_16: u8 = 21;
const SLAB_PAGE_17: u8 = 22;
const SLAB_PAGE_18: u8 = 23;
const SLAB_PAGE_19: u8 = 24;
const SLAB_PAGE_1A: u8 = 25;
const SLAB_PAGE_1B: u8 = 26;
const SLAB_PAGE_1C: u8 = 27;
const SLAB_PAGE_1D: u8 = 28;
const SLAB_PAGE_1F: u8 = 29;
const SLAB_PAGE_20: u8 = 30;
const SLAB_PAGE_21: u8 = 31;
const SLAB_PAGE_22: u8 = 32;
const SLAB_PAGE_23: u8 = 33;
const SLAB_PAGE_24: u8 = 34;
const SLAB_PAGE_2C: u8 = 35;
const SLAB_PAGE_2D: u8 = 36;
const SLAB_PAGE_30: u8 = 37;
const SLAB_PAGE_31: u8 = 38;
const SLAB_PAGE_32: u8 = 39;
const SLAB_PAGE_33: u8 = 40;
const SLAB_PAGE_4D: u8 = 41;
const SLAB_PAGE_A4: u8 = 42;
const SLAB_PAGE_A6: u8 = 43;
const SLAB_PAGE_A7: u8 = 44;
const SLAB_PAGE_A8: u8 = 45;
const SLAB_PAGE_A9: u8 = 46;
const SLAB_PAGE_AA: u8 = 47;
const SLAB_PAGE_AB: u8 = 48;
const SLAB_PAGE_FB: u8 = 49;
const SLAB_PAGE_FD: u8 = 50;
const SLAB_PAGE_FE: u8 = 51;
const SLAB_PAGE_FF: u8 = 52;

/// Total number of distinct 160-byte 5-bit-packed BMP slabs stored in static ROM.
pub const PACKED_SLAB_COUNT: usize = 53;

/// Compile-time generated 5-bit packed BMP slabs (`53 × 160 = 8,480` bytes total).
static PACKED_BMP_SLABS: [[u8; SLAB_BYTES]; PACKED_SLAB_COUNT] = [
    build_uniform_slab(BidiClass::L),  // 0: ALL_L
    build_uniform_slab(BidiClass::ON), // 1: ALL_ON
    build_uniform_slab(BidiClass::AL), // 2: ALL_AL
    build_bmp_page_slab(0x00),         // 3
    build_bmp_page_slab(0x02),         // 4
    build_bmp_page_slab(0x03),         // 5
    build_bmp_page_slab(0x04),         // 6
    build_bmp_page_slab(0x05),         // 7
    build_bmp_page_slab(0x06),         // 8
    build_bmp_page_slab(0x07),         // 9
    build_bmp_page_slab(0x08),         // 10
    build_bmp_page_slab(0x09),         // 11
    build_bmp_page_slab(0x0A),         // 12
    build_bmp_page_slab(0x0B),         // 13
    build_bmp_page_slab(0x0C),         // 14
    build_bmp_page_slab(0x0D),         // 15
    build_bmp_page_slab(0x0E),         // 16
    build_bmp_page_slab(0x0F),         // 17
    build_bmp_page_slab(0x10),         // 18
    build_bmp_page_slab(0x13),         // 19
    build_bmp_page_slab(0x14),         // 20
    build_bmp_page_slab(0x16),         // 21
    build_bmp_page_slab(0x17),         // 22
    build_bmp_page_slab(0x18),         // 23
    build_bmp_page_slab(0x19),         // 24
    build_bmp_page_slab(0x1A),         // 25
    build_bmp_page_slab(0x1B),         // 26
    build_bmp_page_slab(0x1C),         // 27
    build_bmp_page_slab(0x1D),         // 28
    build_bmp_page_slab(0x1F),         // 29
    build_bmp_page_slab(0x20),         // 30
    build_bmp_page_slab(0x21),         // 31
    build_bmp_page_slab(0x22),         // 32
    build_bmp_page_slab(0x23),         // 33
    build_bmp_page_slab(0x24),         // 34
    build_bmp_page_slab(0x2C),         // 35
    build_bmp_page_slab(0x2D),         // 36
    build_bmp_page_slab(0x30),         // 37
    build_bmp_page_slab(0x31),         // 38
    build_bmp_page_slab(0x32),         // 39
    build_bmp_page_slab(0x33),         // 40
    build_bmp_page_slab(0x4D),         // 41
    build_bmp_page_slab(0xA4),         // 42
    build_bmp_page_slab(0xA6),         // 43
    build_bmp_page_slab(0xA7),         // 44
    build_bmp_page_slab(0xA8),         // 45
    build_bmp_page_slab(0xA9),         // 46
    build_bmp_page_slab(0xAA),         // 47
    build_bmp_page_slab(0xAB),         // 48
    build_bmp_page_slab(0xFB),         // 49
    build_bmp_page_slab(0xFD),         // 50
    build_bmp_page_slab(0xFE),         // 51
    build_bmp_page_slab(0xFF),         // 52
];

/// Build the 256-entry BMP page directory mapping `(cp >> 8)` to its packed slab index.
const fn build_bmp_page_index() -> [u8; BMP_PAGE_COUNT] {
    let mut idx = [SLAB_ALL_L; BMP_PAGE_COUNT];
    idx[0x00] = SLAB_PAGE_00;
    idx[0x02] = SLAB_PAGE_02;
    idx[0x03] = SLAB_PAGE_03;
    idx[0x04] = SLAB_PAGE_04;
    idx[0x05] = SLAB_PAGE_05;
    idx[0x06] = SLAB_PAGE_06;
    idx[0x07] = SLAB_PAGE_07;
    idx[0x08] = SLAB_PAGE_08;
    idx[0x09] = SLAB_PAGE_09;
    idx[0x0A] = SLAB_PAGE_0A;
    idx[0x0B] = SLAB_PAGE_0B;
    idx[0x0C] = SLAB_PAGE_0C;
    idx[0x0D] = SLAB_PAGE_0D;
    idx[0x0E] = SLAB_PAGE_0E;
    idx[0x0F] = SLAB_PAGE_0F;
    idx[0x10] = SLAB_PAGE_10;
    idx[0x13] = SLAB_PAGE_13;
    idx[0x14] = SLAB_PAGE_14;
    idx[0x16] = SLAB_PAGE_16;
    idx[0x17] = SLAB_PAGE_17;
    idx[0x18] = SLAB_PAGE_18;
    idx[0x19] = SLAB_PAGE_19;
    idx[0x1A] = SLAB_PAGE_1A;
    idx[0x1B] = SLAB_PAGE_1B;
    idx[0x1C] = SLAB_PAGE_1C;
    idx[0x1D] = SLAB_PAGE_1D;
    idx[0x1F] = SLAB_PAGE_1F;
    idx[0x20] = SLAB_PAGE_20;
    idx[0x21] = SLAB_PAGE_21;
    idx[0x22] = SLAB_PAGE_22;
    idx[0x23] = SLAB_PAGE_23;
    idx[0x24] = SLAB_PAGE_24;
    idx[0x25] = SLAB_ALL_ON;
    idx[0x26] = SLAB_ALL_ON;
    idx[0x27] = SLAB_ALL_ON;
    idx[0x29] = SLAB_ALL_ON;
    idx[0x2A] = SLAB_ALL_ON;
    idx[0x2B] = SLAB_ALL_ON;
    idx[0x2C] = SLAB_PAGE_2C;
    idx[0x2D] = SLAB_PAGE_2D;
    idx[0x2E] = SLAB_ALL_ON;
    idx[0x2F] = SLAB_ALL_ON;
    idx[0x30] = SLAB_PAGE_30;
    idx[0x31] = SLAB_PAGE_31;
    idx[0x32] = SLAB_PAGE_32;
    idx[0x33] = SLAB_PAGE_33;
    idx[0x4D] = SLAB_PAGE_4D;
    idx[0xA4] = SLAB_PAGE_A4;
    idx[0xA6] = SLAB_PAGE_A6;
    idx[0xA7] = SLAB_PAGE_A7;
    idx[0xA8] = SLAB_PAGE_A8;
    idx[0xA9] = SLAB_PAGE_A9;
    idx[0xAA] = SLAB_PAGE_AA;
    idx[0xAB] = SLAB_PAGE_AB;
    idx[0xFB] = SLAB_PAGE_FB;
    idx[0xFC] = SLAB_ALL_AL;
    idx[0xFD] = SLAB_PAGE_FD;
    idx[0xFE] = SLAB_PAGE_FE;
    idx[0xFF] = SLAB_PAGE_FF;
    idx
}

/// 256-byte page directory indexing into [`PACKED_BMP_SLABS`].
static BMP_PAGE_INDEX: [u8; BMP_PAGE_COUNT] = build_bmp_page_index();

// ============================================================================
// Supplementary Plane Range Table (U+10000..=U+10FFFF)
// ============================================================================

/// Inclusive codepoint range `[start, end]` with uniform non-`L` [`BidiClass`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SupplementaryRange {
    start: u32,
    end: u32,
    class: BidiClass,
}

/// Strictly sorted, non-overlapping supplementary-plane non-`L` UAX #9 ranges.
///
/// Any supplementary codepoint not matched by this table defaults to `BidiClass::L`
/// (covering CJK Ext B–I, Mathematical Alphanumeric letters, Deseret, Shavian, etc.).
static SUPPLEMENTARY_RANGES: &[SupplementaryRange] = &[
    // Aegean / Ancient Greek / Ancient Symbols (ON)
    SupplementaryRange {
        start: 0x10140,
        end: 0x1018C,
        class: BidiClass::ON,
    },
    SupplementaryRange {
        start: 0x10190,
        end: 0x1019C,
        class: BidiClass::ON,
    },
    SupplementaryRange {
        start: 0x101FD,
        end: 0x101FD,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x102E0,
        end: 0x102E0,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x102E1,
        end: 0x102FB,
        class: BidiClass::EN,
    },
    SupplementaryRange {
        start: 0x10376,
        end: 0x1037A,
        class: BidiClass::NSM,
    },
    // Cypriot, Imperial Aramaic, Palmyrene, Nabataean, Hatran, Phoenician, Lydian, Meroitic (R)
    SupplementaryRange {
        start: 0x10800,
        end: 0x109FF,
        class: BidiClass::R,
    },
    // Kharoshthi combining marks & letters
    SupplementaryRange {
        start: 0x10A00,
        end: 0x10A00,
        class: BidiClass::R,
    },
    SupplementaryRange {
        start: 0x10A01,
        end: 0x10A03,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10A05,
        end: 0x10A06,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10A0C,
        end: 0x10A0F,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10A10,
        end: 0x10A37,
        class: BidiClass::R,
    },
    SupplementaryRange {
        start: 0x10A38,
        end: 0x10A3A,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10A3F,
        end: 0x10A3F,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10A40,
        end: 0x10AE4,
        class: BidiClass::R,
    },
    SupplementaryRange {
        start: 0x10AE5,
        end: 0x10AE6,
        class: BidiClass::NSM,
    },
    // Manichaean, Avestan, Inscriptional Parthian/Pahlavi, Psalter Pahlavi, Old Turkic, Old Hungarian
    SupplementaryRange {
        start: 0x10AE7,
        end: 0x10CFF,
        class: BidiClass::R,
    },
    // Hanifi Rohingya (AL + NSM)
    SupplementaryRange {
        start: 0x10D00,
        end: 0x10D23,
        class: BidiClass::AL,
    },
    SupplementaryRange {
        start: 0x10D24,
        end: 0x10D27,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10D28,
        end: 0x10D3F,
        class: BidiClass::AL,
    },
    // Rumi Numeral Symbols (AN)
    SupplementaryRange {
        start: 0x10E60,
        end: 0x10E7E,
        class: BidiClass::AN,
    },
    // Yezidi (AL + NSM)
    SupplementaryRange {
        start: 0x10E80,
        end: 0x10EAA,
        class: BidiClass::AL,
    },
    SupplementaryRange {
        start: 0x10EAB,
        end: 0x10EAC,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10EAD,
        end: 0x10EBF,
        class: BidiClass::AL,
    },
    // Arabic Extended-C (NSM / AL)
    SupplementaryRange {
        start: 0x10EC2,
        end: 0x10EC4,
        class: BidiClass::AL,
    },
    SupplementaryRange {
        start: 0x10EFC,
        end: 0x10EFF,
        class: BidiClass::NSM,
    },
    // Old Sogdian, Sogdian, Old Uyghur, Chorasmian, Elymaic (AL / R)
    SupplementaryRange {
        start: 0x10F00,
        end: 0x10F2F,
        class: BidiClass::R,
    },
    SupplementaryRange {
        start: 0x10F30,
        end: 0x10F45,
        class: BidiClass::AL,
    },
    SupplementaryRange {
        start: 0x10F46,
        end: 0x10F50,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10F51,
        end: 0x10F81,
        class: BidiClass::AL,
    },
    SupplementaryRange {
        start: 0x10F82,
        end: 0x10F85,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x10F86,
        end: 0x10FFF,
        class: BidiClass::AL,
    },
    // Mathematical Alphanumeric Symbols digits (EN)
    SupplementaryRange {
        start: 0x1D7CE,
        end: 0x1D7FF,
        class: BidiClass::EN,
    },
    // Mende Kikakui (R)
    SupplementaryRange {
        start: 0x1E800,
        end: 0x1E8CF,
        class: BidiClass::R,
    },
    SupplementaryRange {
        start: 0x1E8D0,
        end: 0x1E8D6,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x1E8D7,
        end: 0x1E8FF,
        class: BidiClass::R,
    },
    // Adlam (R + NSM)
    SupplementaryRange {
        start: 0x1E900,
        end: 0x1E943,
        class: BidiClass::R,
    },
    SupplementaryRange {
        start: 0x1E944,
        end: 0x1E94A,
        class: BidiClass::NSM,
    },
    SupplementaryRange {
        start: 0x1E94B,
        end: 0x1E9FF,
        class: BidiClass::R,
    },
    // Indic Siyaq & Ottoman Siyaq Numbers (AL)
    SupplementaryRange {
        start: 0x1EC70,
        end: 0x1ECBF,
        class: BidiClass::AL,
    },
    SupplementaryRange {
        start: 0x1ED00,
        end: 0x1ED4F,
        class: BidiClass::AL,
    },
    // Arabic Mathematical Alphabetic Symbols (AL)
    SupplementaryRange {
        start: 0x1EE00,
        end: 0x1EEFF,
        class: BidiClass::AL,
    },
    // Mahjong, Domino, Playing Cards, Enclosed Alphanumeric Supplement digits
    SupplementaryRange {
        start: 0x1F000,
        end: 0x1F0FF,
        class: BidiClass::ON,
    },
    SupplementaryRange {
        start: 0x1F100,
        end: 0x1F10A,
        class: BidiClass::EN,
    },
    SupplementaryRange {
        start: 0x1F10B,
        end: 0x1F10F,
        class: BidiClass::ON,
    },
    // Misc Symbols & Pictographs, Emoticons, Ornamental Dingbats, Transport, Alchemical, Geometric Ext, Chess
    SupplementaryRange {
        start: 0x1F300,
        end: 0x1FAFF,
        class: BidiClass::ON,
    },
    // Tags block (BN)
    SupplementaryRange {
        start: 0xE0000,
        end: 0xE007F,
        class: BidiClass::BN,
    },
    // Variation Selectors Supplement (NSM)
    SupplementaryRange {
        start: 0xE0100,
        end: 0xE01EF,
        class: BidiClass::NSM,
    },
];

/// Look up the UAX #9 [`BidiClass`] for any Unicode codepoint `cp` (`0x0000..=0x10FFFF`).
#[inline]
pub fn bidi_class_u32(cp: u32) -> BidiClass {
    if cp <= 0xFFFF {
        let page = (cp >> 8) as usize;
        let offset = (cp & 0xFF) as usize;
        let slab_idx = BMP_PAGE_INDEX[page] as usize;
        return unpack_5bit_entry(&PACKED_BMP_SLABS[slab_idx], offset);
    }
    lookup_supplementary_bidi_class(cp)
}

/// Look up the UAX #9 [`BidiClass`] for a Rust `char`.
#[inline]
pub fn bidi_class(ch: char) -> BidiClass {
    bidi_class_u32(ch as u32)
}

fn lookup_supplementary_bidi_class(cp: u32) -> BidiClass {
    let idx = SUPPLEMENTARY_RANGES.partition_point(|r| r.end < cp);
    if let Some(range) = SUPPLEMENTARY_RANGES.get(idx)
        && (range.start..=range.end).contains(&cp)
    {
        return range.class;
    }
    BidiClass::L
}

// ============================================================================
// Unicode Bidi_Paired_Bracket_Type (o / c / n) & BidiBrackets Table (UAX #9 N0)
// ============================================================================

/// Unicode `Bidi_Paired_Bracket_Type` property (`o`, `c`, `n`) used by Rule N0 (BPA).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum BidiPairedBracketType {
    /// Opening paired bracket (`o`).
    Open,
    /// Closing paired bracket (`c`).
    Close,
    /// Not a paired bracket (`n`).
    #[default]
    None,
}

impl BidiPairedBracketType {
    /// Canonical Unicode single-character property value (`'o'`, `'c'`, `'n'`).
    #[inline]
    pub const fn code(self) -> char {
        match self {
            Self::Open => 'o',
            Self::Close => 'c',
            Self::None => 'n',
        }
    }

    #[inline]
    pub const fn is_open(self) -> bool {
        matches!(self, Self::Open)
    }

    #[inline]
    pub const fn is_close(self) -> bool {
        matches!(self, Self::Close)
    }

    #[inline]
    pub const fn is_bracket(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// A single entry from Unicode `BidiBrackets.txt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairedBracketEntry {
    pub codepoint: char,
    pub pair: char,
    pub kind: BidiPairedBracketType,
}

/// Strictly sorted Unicode `BidiBrackets.txt` table covering ASCII, Tibetan, Ogham,
/// General Punctuation, Superscripts/Subscripts, Misc Technical, Dingbats, Math
/// Symbols A/B, Supplemental Punctuation, CJK Symbols & Punctuation, Arabic Ornate
/// Parentheses, Small Form Variants, and Fullwidth Forms.
static PAIRED_BRACKET_TABLE: &[PairedBracketEntry] = &[
    PairedBracketEntry {
        codepoint: '\u{0028}',
        pair: '\u{0029}',
        kind: BidiPairedBracketType::Open,
    }, // ( )
    PairedBracketEntry {
        codepoint: '\u{0029}',
        pair: '\u{0028}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{005B}',
        pair: '\u{005D}',
        kind: BidiPairedBracketType::Open,
    }, // [ ]
    PairedBracketEntry {
        codepoint: '\u{005D}',
        pair: '\u{005B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{007B}',
        pair: '\u{007D}',
        kind: BidiPairedBracketType::Open,
    }, // { }
    PairedBracketEntry {
        codepoint: '\u{007D}',
        pair: '\u{007B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{0F3A}',
        pair: '\u{0F3B}',
        kind: BidiPairedBracketType::Open,
    }, // ༺ ༻
    PairedBracketEntry {
        codepoint: '\u{0F3B}',
        pair: '\u{0F3A}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{0F3C}',
        pair: '\u{0F3D}',
        kind: BidiPairedBracketType::Open,
    }, // ༼ ༽
    PairedBracketEntry {
        codepoint: '\u{0F3D}',
        pair: '\u{0F3C}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{169B}',
        pair: '\u{169C}',
        kind: BidiPairedBracketType::Open,
    }, // ᚛ ᚜
    PairedBracketEntry {
        codepoint: '\u{169C}',
        pair: '\u{169B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2045}',
        pair: '\u{2046}',
        kind: BidiPairedBracketType::Open,
    }, // ⁅ ⁆
    PairedBracketEntry {
        codepoint: '\u{2046}',
        pair: '\u{2045}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{207D}',
        pair: '\u{207E}',
        kind: BidiPairedBracketType::Open,
    }, // ⁽ ⁾
    PairedBracketEntry {
        codepoint: '\u{207E}',
        pair: '\u{207D}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{208D}',
        pair: '\u{208E}',
        kind: BidiPairedBracketType::Open,
    }, // ₍ ₎
    PairedBracketEntry {
        codepoint: '\u{208E}',
        pair: '\u{208D}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2308}',
        pair: '\u{2309}',
        kind: BidiPairedBracketType::Open,
    }, // ⌈ ⌉
    PairedBracketEntry {
        codepoint: '\u{2309}',
        pair: '\u{2308}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{230A}',
        pair: '\u{230B}',
        kind: BidiPairedBracketType::Open,
    }, // ⌊ ⌋
    PairedBracketEntry {
        codepoint: '\u{230B}',
        pair: '\u{230A}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2329}',
        pair: '\u{232A}',
        kind: BidiPairedBracketType::Open,
    }, // 〈 〉 (canon eq U+3008/3009)
    PairedBracketEntry {
        codepoint: '\u{232A}',
        pair: '\u{2329}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2768}',
        pair: '\u{2769}',
        kind: BidiPairedBracketType::Open,
    }, // ❨ ❩
    PairedBracketEntry {
        codepoint: '\u{2769}',
        pair: '\u{2768}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{276A}',
        pair: '\u{276B}',
        kind: BidiPairedBracketType::Open,
    }, // ❪ ❫
    PairedBracketEntry {
        codepoint: '\u{276B}',
        pair: '\u{276A}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{276C}',
        pair: '\u{276D}',
        kind: BidiPairedBracketType::Open,
    }, // ❬ ❭
    PairedBracketEntry {
        codepoint: '\u{276D}',
        pair: '\u{276C}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{276E}',
        pair: '\u{276F}',
        kind: BidiPairedBracketType::Open,
    }, // ❮ ❯
    PairedBracketEntry {
        codepoint: '\u{276F}',
        pair: '\u{276E}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2770}',
        pair: '\u{2771}',
        kind: BidiPairedBracketType::Open,
    }, // ❰ ❱
    PairedBracketEntry {
        codepoint: '\u{2771}',
        pair: '\u{2770}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2772}',
        pair: '\u{2773}',
        kind: BidiPairedBracketType::Open,
    }, // ❲ ❳
    PairedBracketEntry {
        codepoint: '\u{2773}',
        pair: '\u{2772}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2774}',
        pair: '\u{2775}',
        kind: BidiPairedBracketType::Open,
    }, // ❴ ❵
    PairedBracketEntry {
        codepoint: '\u{2775}',
        pair: '\u{2774}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{27C5}',
        pair: '\u{27C6}',
        kind: BidiPairedBracketType::Open,
    }, // ⟅ ⟆
    PairedBracketEntry {
        codepoint: '\u{27C6}',
        pair: '\u{27C5}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{27E6}',
        pair: '\u{27E7}',
        kind: BidiPairedBracketType::Open,
    }, // ⟦ ⟧
    PairedBracketEntry {
        codepoint: '\u{27E7}',
        pair: '\u{27E6}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{27E8}',
        pair: '\u{27E9}',
        kind: BidiPairedBracketType::Open,
    }, // ⟨ ⟩
    PairedBracketEntry {
        codepoint: '\u{27E9}',
        pair: '\u{27E8}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{27EA}',
        pair: '\u{27EB}',
        kind: BidiPairedBracketType::Open,
    }, // ⟪ ⟫
    PairedBracketEntry {
        codepoint: '\u{27EB}',
        pair: '\u{27EA}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{27EC}',
        pair: '\u{27ED}',
        kind: BidiPairedBracketType::Open,
    }, // ⟬ ⟭
    PairedBracketEntry {
        codepoint: '\u{27ED}',
        pair: '\u{27EC}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{27EE}',
        pair: '\u{27EF}',
        kind: BidiPairedBracketType::Open,
    }, // ⟮ ⟯
    PairedBracketEntry {
        codepoint: '\u{27EF}',
        pair: '\u{27EE}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2983}',
        pair: '\u{2984}',
        kind: BidiPairedBracketType::Open,
    }, // ⦃ ⦄
    PairedBracketEntry {
        codepoint: '\u{2984}',
        pair: '\u{2983}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2985}',
        pair: '\u{2986}',
        kind: BidiPairedBracketType::Open,
    }, // ⦅ ⦆
    PairedBracketEntry {
        codepoint: '\u{2986}',
        pair: '\u{2985}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2987}',
        pair: '\u{2988}',
        kind: BidiPairedBracketType::Open,
    }, // ⦇ ⦈
    PairedBracketEntry {
        codepoint: '\u{2988}',
        pair: '\u{2987}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2989}',
        pair: '\u{298A}',
        kind: BidiPairedBracketType::Open,
    }, // ⦉ ⦊
    PairedBracketEntry {
        codepoint: '\u{298A}',
        pair: '\u{2989}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{298B}',
        pair: '\u{298C}',
        kind: BidiPairedBracketType::Open,
    }, // ⦋ ⦌
    PairedBracketEntry {
        codepoint: '\u{298C}',
        pair: '\u{298B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{298D}',
        pair: '\u{2990}',
        kind: BidiPairedBracketType::Open,
    }, // ⦍ ⦐
    PairedBracketEntry {
        codepoint: '\u{298E}',
        pair: '\u{298F}',
        kind: BidiPairedBracketType::Close,
    }, // ⦎ ⦏
    PairedBracketEntry {
        codepoint: '\u{298F}',
        pair: '\u{298E}',
        kind: BidiPairedBracketType::Open,
    },
    PairedBracketEntry {
        codepoint: '\u{2990}',
        pair: '\u{298D}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2991}',
        pair: '\u{2992}',
        kind: BidiPairedBracketType::Open,
    }, // ⦑ ⦒
    PairedBracketEntry {
        codepoint: '\u{2992}',
        pair: '\u{2991}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2993}',
        pair: '\u{2994}',
        kind: BidiPairedBracketType::Open,
    }, // ⦓ ⦔
    PairedBracketEntry {
        codepoint: '\u{2994}',
        pair: '\u{2993}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2995}',
        pair: '\u{2996}',
        kind: BidiPairedBracketType::Open,
    }, // ⦕ ⦖
    PairedBracketEntry {
        codepoint: '\u{2996}',
        pair: '\u{2995}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2997}',
        pair: '\u{2998}',
        kind: BidiPairedBracketType::Open,
    }, // ⦗ ⦘
    PairedBracketEntry {
        codepoint: '\u{2998}',
        pair: '\u{2997}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{29D8}',
        pair: '\u{29D9}',
        kind: BidiPairedBracketType::Open,
    }, // ⧘ ⧙
    PairedBracketEntry {
        codepoint: '\u{29D9}',
        pair: '\u{29D8}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{29DA}',
        pair: '\u{29DB}',
        kind: BidiPairedBracketType::Open,
    }, // ⧚ ⧛
    PairedBracketEntry {
        codepoint: '\u{29DB}',
        pair: '\u{29DA}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{29FC}',
        pair: '\u{29FD}',
        kind: BidiPairedBracketType::Open,
    }, // ⧼ ⧽
    PairedBracketEntry {
        codepoint: '\u{29FD}',
        pair: '\u{29FC}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E22}',
        pair: '\u{2E23}',
        kind: BidiPairedBracketType::Open,
    }, // ⸢ ⸣
    PairedBracketEntry {
        codepoint: '\u{2E23}',
        pair: '\u{2E22}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E24}',
        pair: '\u{2E25}',
        kind: BidiPairedBracketType::Open,
    }, // ⸤ ⸥
    PairedBracketEntry {
        codepoint: '\u{2E25}',
        pair: '\u{2E24}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E26}',
        pair: '\u{2E27}',
        kind: BidiPairedBracketType::Open,
    }, // ⸦ ⸧
    PairedBracketEntry {
        codepoint: '\u{2E27}',
        pair: '\u{2E26}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E28}',
        pair: '\u{2E29}',
        kind: BidiPairedBracketType::Open,
    }, // ⸨ ⸩
    PairedBracketEntry {
        codepoint: '\u{2E29}',
        pair: '\u{2E28}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E55}',
        pair: '\u{2E56}',
        kind: BidiPairedBracketType::Open,
    }, // ⹕ ⹖
    PairedBracketEntry {
        codepoint: '\u{2E56}',
        pair: '\u{2E55}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E57}',
        pair: '\u{2E58}',
        kind: BidiPairedBracketType::Open,
    }, // ⹗ ⹘
    PairedBracketEntry {
        codepoint: '\u{2E58}',
        pair: '\u{2E57}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E59}',
        pair: '\u{2E5A}',
        kind: BidiPairedBracketType::Open,
    }, // ⹙ ⹚
    PairedBracketEntry {
        codepoint: '\u{2E5A}',
        pair: '\u{2E59}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{2E5B}',
        pair: '\u{2E5C}',
        kind: BidiPairedBracketType::Open,
    }, // ⹛ ⹜
    PairedBracketEntry {
        codepoint: '\u{2E5C}',
        pair: '\u{2E5B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{3008}',
        pair: '\u{3009}',
        kind: BidiPairedBracketType::Open,
    }, // 〈 〉
    PairedBracketEntry {
        codepoint: '\u{3009}',
        pair: '\u{3008}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{300A}',
        pair: '\u{300B}',
        kind: BidiPairedBracketType::Open,
    }, // 《 》
    PairedBracketEntry {
        codepoint: '\u{300B}',
        pair: '\u{300A}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{300C}',
        pair: '\u{300D}',
        kind: BidiPairedBracketType::Open,
    }, // 「 」
    PairedBracketEntry {
        codepoint: '\u{300D}',
        pair: '\u{300C}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{300E}',
        pair: '\u{300F}',
        kind: BidiPairedBracketType::Open,
    }, // 『 』
    PairedBracketEntry {
        codepoint: '\u{300F}',
        pair: '\u{300E}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{3010}',
        pair: '\u{3011}',
        kind: BidiPairedBracketType::Open,
    }, // 【 】
    PairedBracketEntry {
        codepoint: '\u{3011}',
        pair: '\u{3010}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{3014}',
        pair: '\u{3015}',
        kind: BidiPairedBracketType::Open,
    }, // 〔 〕
    PairedBracketEntry {
        codepoint: '\u{3015}',
        pair: '\u{3014}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{3016}',
        pair: '\u{3017}',
        kind: BidiPairedBracketType::Open,
    }, // 〖 〗
    PairedBracketEntry {
        codepoint: '\u{3017}',
        pair: '\u{3016}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{3018}',
        pair: '\u{3019}',
        kind: BidiPairedBracketType::Open,
    }, // 〘 〙
    PairedBracketEntry {
        codepoint: '\u{3019}',
        pair: '\u{3018}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{301A}',
        pair: '\u{301B}',
        kind: BidiPairedBracketType::Open,
    }, // 〚 〛
    PairedBracketEntry {
        codepoint: '\u{301B}',
        pair: '\u{301A}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FD3E}',
        pair: '\u{FD3F}',
        kind: BidiPairedBracketType::Close,
    }, // ﴾ Ornate Left Paren (c in Arabic)
    PairedBracketEntry {
        codepoint: '\u{FD3F}',
        pair: '\u{FD3E}',
        kind: BidiPairedBracketType::Open,
    }, // ﴿ Ornate Right Paren (o in Arabic)
    PairedBracketEntry {
        codepoint: '\u{FE59}',
        pair: '\u{FE5A}',
        kind: BidiPairedBracketType::Open,
    }, // ﹙ ﹚
    PairedBracketEntry {
        codepoint: '\u{FE5A}',
        pair: '\u{FE59}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FE5B}',
        pair: '\u{FE5C}',
        kind: BidiPairedBracketType::Open,
    }, // ﹛ ﹜
    PairedBracketEntry {
        codepoint: '\u{FE5C}',
        pair: '\u{FE5B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FE5D}',
        pair: '\u{FE5E}',
        kind: BidiPairedBracketType::Open,
    }, // ﹝ ﹞
    PairedBracketEntry {
        codepoint: '\u{FE5E}',
        pair: '\u{FE5D}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FF08}',
        pair: '\u{FF09}',
        kind: BidiPairedBracketType::Open,
    }, // （ ）
    PairedBracketEntry {
        codepoint: '\u{FF09}',
        pair: '\u{FF08}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FF3B}',
        pair: '\u{FF3D}',
        kind: BidiPairedBracketType::Open,
    }, // ［ ］
    PairedBracketEntry {
        codepoint: '\u{FF3D}',
        pair: '\u{FF3B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FF5B}',
        pair: '\u{FF5D}',
        kind: BidiPairedBracketType::Open,
    }, // ｛ ｝
    PairedBracketEntry {
        codepoint: '\u{FF5D}',
        pair: '\u{FF5B}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FF5F}',
        pair: '\u{FF60}',
        kind: BidiPairedBracketType::Open,
    }, // ｟ ｠
    PairedBracketEntry {
        codepoint: '\u{FF60}',
        pair: '\u{FF5F}',
        kind: BidiPairedBracketType::Close,
    },
    PairedBracketEntry {
        codepoint: '\u{FF62}',
        pair: '\u{FF63}',
        kind: BidiPairedBracketType::Open,
    }, // ｢ ｣
    PairedBracketEntry {
        codepoint: '\u{FF63}',
        pair: '\u{FF62}',
        kind: BidiPairedBracketType::Close,
    },
];

/// Return the [`BidiPairedBracketType`] (`Open`, `Close`, or `None`) of `ch`.
#[inline]
pub fn paired_bracket_type(ch: char) -> BidiPairedBracketType {
    match PAIRED_BRACKET_TABLE.binary_search_by_key(&ch, |e| e.codepoint) {
        Ok(idx) => PAIRED_BRACKET_TABLE[idx].kind,
        Err(_) => BidiPairedBracketType::None,
    }
}

/// Return `(paired_char, bracket_type)` if `ch` is a Unicode paired bracket.
#[inline]
pub fn paired_bracket(ch: char) -> Option<(char, BidiPairedBracketType)> {
    PAIRED_BRACKET_TABLE
        .binary_search_by_key(&ch, |e| e.codepoint)
        .ok()
        .map(|idx| {
            let entry = PAIRED_BRACKET_TABLE[idx];
            (entry.pair, entry.kind)
        })
}

/// Canonical bracket equivalence per UAX #9 BD16:
/// maps `U+2329` ↔ `U+3008` and `U+232A` ↔ `U+3009` to a single canonical representative.
#[inline]
pub const fn canonical_bracket_equiv(ch: char) -> char {
    match ch {
        '\u{2329}' => '\u{3008}',
        '\u{232A}' => '\u{3009}',
        other => other,
    }
}

/// Returns `true` if `open` and `close` form a matching UAX #9 paired bracket pair
/// (accounting for canonical equivalence of `U+2329`/`U+3008` and `U+232A`/`U+3009`).
#[inline]
pub fn brackets_match(open: char, close: char) -> bool {
    let Some((expected_close, kind)) = paired_bracket(open) else {
        return false;
    };
    if kind != BidiPairedBracketType::Open {
        return false;
    }
    canonical_bracket_equiv(expected_close) == canonical_bracket_equiv(close)
}

// ============================================================================
// Unicode BidiMirroring.txt Exact Glyph Mirroring Table (UAX #9 Rule L4)
// ============================================================================

/// Strictly sorted Unicode `BidiMirroring.txt` exact glyph mirroring pairs `(source, mirrored)`.
///
/// Covers ASCII delimiters/angles, Latin guillemets, Tibetan/Ogham brackets, general
/// punctuation, mathematical operators, set relations, arrows/turnstiles, integrals,
/// CJK/fullwidth/halfwidth/small-form brackets, and Arabic ornate parentheses.
static BIDI_MIRROR_TABLE: &[(char, char)] = &[
    ('\u{0028}', '\u{0029}'), // ( -> )
    ('\u{0029}', '\u{0028}'), // ) -> (
    ('\u{003C}', '\u{003E}'), // < -> >
    ('\u{003E}', '\u{003C}'), // > -> <
    ('\u{005B}', '\u{005D}'), // [ -> ]
    ('\u{005D}', '\u{005B}'), // ] -> [
    ('\u{007B}', '\u{007D}'), // { -> }
    ('\u{007D}', '\u{007B}'), // } -> {
    ('\u{00AB}', '\u{00BB}'), // « -> »
    ('\u{00BB}', '\u{00AB}'), // » -> «
    ('\u{0F3A}', '\u{0F3B}'), // ༺ -> ༻
    ('\u{0F3B}', '\u{0F3A}'), // ༻ -> ༺
    ('\u{0F3C}', '\u{0F3D}'), // ༼ -> ༽
    ('\u{0F3D}', '\u{0F3C}'), // ༽ -> ༼
    ('\u{169B}', '\u{169C}'), // ᚛ -> ᚜
    ('\u{169C}', '\u{169B}'), // ᚜ -> ᚛
    ('\u{2039}', '\u{203A}'), // ‹ -> ›
    ('\u{203A}', '\u{2039}'), // › -> ‹
    ('\u{2045}', '\u{2046}'), // ⁅ -> ⁆
    ('\u{2046}', '\u{2045}'), // ⁆ -> ⁅
    ('\u{207D}', '\u{207E}'), // ⁽ -> ⁾
    ('\u{207E}', '\u{207D}'), // ⁾ -> ⁽
    ('\u{208D}', '\u{208E}'), // ₍ -> ₎
    ('\u{208E}', '\u{208D}'), // ₎ -> ₍
    ('\u{2208}', '\u{220B}'), // ∈ -> ∋
    ('\u{2209}', '\u{220C}'), // ∉ -> ∌
    ('\u{220A}', '\u{220D}'), // ∊ -> ∍
    ('\u{220B}', '\u{2208}'), // ∋ -> ∈
    ('\u{220C}', '\u{2209}'), // ∌ -> ∉
    ('\u{220D}', '\u{220A}'), // ∍ -> ∊
    ('\u{2215}', '\u{29F5}'), // ∕ -> ⧵
    ('\u{221F}', '\u{2BFE}'), // ∟ -> ⯾
    ('\u{2220}', '\u{29A3}'), // ∠ -> ⦣
    ('\u{2221}', '\u{299B}'), // ∡ -> ⦛
    ('\u{2222}', '\u{29A0}'), // ∢ -> ⦠
    ('\u{2224}', '\u{2AEE}'), // ∤ -> ⫮
    ('\u{223C}', '\u{223D}'), // ∼ -> ∽
    ('\u{223D}', '\u{223C}'), // ∽ -> ∼
    ('\u{2243}', '\u{22CD}'), // ≃ -> ⋍
    ('\u{2245}', '\u{224C}'), // ≅ -> ≌
    ('\u{224C}', '\u{2245}'), // ≌ -> ≅
    ('\u{2252}', '\u{2253}'), // ≒ -> ≓
    ('\u{2253}', '\u{2252}'), // ≓ -> ≒
    ('\u{2254}', '\u{2255}'), // ≔ -> ≕
    ('\u{2255}', '\u{2254}'), // ≕ -> ≔
    ('\u{2264}', '\u{2265}'), // ≤ -> ≥
    ('\u{2265}', '\u{2264}'), // ≥ -> ≤
    ('\u{2266}', '\u{2267}'), // ≦ -> ≧
    ('\u{2267}', '\u{2266}'), // ≧ -> ≦
    ('\u{2268}', '\u{2269}'), // ≨ -> ≩
    ('\u{2269}', '\u{2268}'), // ≩ -> ≨
    ('\u{226A}', '\u{226B}'), // ≪ -> ≫
    ('\u{226B}', '\u{226A}'), // ≫ -> ≪
    ('\u{226E}', '\u{226F}'), // ≮ -> ≯
    ('\u{226F}', '\u{226E}'), // ≯ -> ≮
    ('\u{2270}', '\u{2271}'), // ≰ -> ≱
    ('\u{2271}', '\u{2270}'), // ≱ -> ≰
    ('\u{2272}', '\u{2273}'), // ≲ -> ≳
    ('\u{2273}', '\u{2272}'), // ≳ -> ≲
    ('\u{2274}', '\u{2275}'), // ≴ -> ≵
    ('\u{2275}', '\u{2274}'), // ≵ -> ≴
    ('\u{2276}', '\u{2277}'), // ≶ -> ≷
    ('\u{2277}', '\u{2276}'), // ≷ -> ≶
    ('\u{2278}', '\u{2279}'), // ≸ -> ≹
    ('\u{2279}', '\u{2278}'), // ≹ -> ≸
    ('\u{227A}', '\u{227B}'), // ≺ -> ≻
    ('\u{227B}', '\u{227A}'), // ≻ -> ≺
    ('\u{227C}', '\u{227D}'), // ≼ -> ≽
    ('\u{227D}', '\u{227C}'), // ≽ -> ≼
    ('\u{227E}', '\u{227F}'), // ≾ -> ≿
    ('\u{227F}', '\u{227E}'), // ≿ -> ≾
    ('\u{2280}', '\u{2281}'), // ⊀ -> ⊁
    ('\u{2281}', '\u{2280}'), // ⊁ -> ⊀
    ('\u{2282}', '\u{2283}'), // ⊂ -> ⊃
    ('\u{2283}', '\u{2282}'), // ⊃ -> ⊂
    ('\u{2284}', '\u{2285}'), // ⊄ -> ⊅
    ('\u{2285}', '\u{2284}'), // ⊅ -> ⊄
    ('\u{2286}', '\u{2287}'), // ⊆ -> ⊇
    ('\u{2287}', '\u{2286}'), // ⊇ -> ⊆
    ('\u{2288}', '\u{2289}'), // ⊈ -> ⊉
    ('\u{2289}', '\u{2288}'), // ⊉ -> ⊈
    ('\u{228A}', '\u{228B}'), // ⊊ -> ⊋
    ('\u{228B}', '\u{228A}'), // ⊋ -> ⊊
    ('\u{228F}', '\u{2290}'), // ⊏ -> ⊐
    ('\u{2290}', '\u{228F}'), // ⊐ -> ⊏
    ('\u{2291}', '\u{2292}'), // ⊑ -> ⊒
    ('\u{2292}', '\u{2291}'), // ⊒ -> ⊑
    ('\u{2298}', '\u{29B8}'), // ⊘ -> ⦸
    ('\u{22A2}', '\u{22A3}'), // ⊢ -> ⊣
    ('\u{22A3}', '\u{22A2}'), // ⊣ -> ⊢
    ('\u{22A6}', '\u{2ADE}'), // ⊦ -> ⫞
    ('\u{22A8}', '\u{2AE4}'), // ⊨ -> ⫤
    ('\u{22A9}', '\u{2AE3}'), // ⊩ -> ⫣
    ('\u{22AB}', '\u{2AE5}'), // ⊫ -> ⫥
    ('\u{22B0}', '\u{22B1}'), // ⊰ -> ⊱
    ('\u{22B1}', '\u{22B0}'), // ⊱ -> ⊰
    ('\u{22B2}', '\u{22B3}'), // ⊲ -> ⊳
    ('\u{22B3}', '\u{22B2}'), // ⊳ -> ⊲
    ('\u{22B4}', '\u{22B5}'), // ⊴ -> ⊵
    ('\u{22B5}', '\u{22B4}'), // ⊵ -> ⊴
    ('\u{22B6}', '\u{22B7}'), // ⊶ -> ⊷
    ('\u{22B7}', '\u{22B6}'), // ⊷ -> ⊶
    ('\u{22B8}', '\u{27DC}'), // ⊸ -> ⟜
    ('\u{22C9}', '\u{22CA}'), // ⋉ -> ⋊
    ('\u{22CA}', '\u{22C9}'), // ⋊ -> ⋉
    ('\u{22CB}', '\u{22CC}'), // ⋋ -> ⋌
    ('\u{22CC}', '\u{22CB}'), // ⋌ -> ⋋
    ('\u{22CD}', '\u{2243}'), // ⋍ -> ≃
    ('\u{22D0}', '\u{22D1}'), // ⋐ -> ⋑
    ('\u{22D1}', '\u{22D0}'), // ⋑ -> ⋐
    ('\u{22D6}', '\u{22D7}'), // ⋖ -> ⋗
    ('\u{22D7}', '\u{22D6}'), // ⋗ -> ⋖
    ('\u{22D8}', '\u{22D9}'), // ⋘ -> ⋙
    ('\u{22D9}', '\u{22D8}'), // ⋙ -> ⋘
    ('\u{22DA}', '\u{22DB}'), // ⋚ -> ⋛
    ('\u{22DB}', '\u{22DA}'), // ⋛ -> ⋚
    ('\u{22DC}', '\u{22DD}'), // ⋜ -> ⋝
    ('\u{22DD}', '\u{22DC}'), // ⋝ -> ⋜
    ('\u{22DE}', '\u{22DF}'), // ⋞ -> ⋟
    ('\u{22DF}', '\u{22DE}'), // ⋟ -> ⋞
    ('\u{22E0}', '\u{22E1}'), // ⋠ -> ⋡
    ('\u{22E1}', '\u{22E0}'), // ⋡ -> ⋠
    ('\u{22E2}', '\u{22E3}'), // ⋢ -> ⋣
    ('\u{22E3}', '\u{22E2}'), // ⋣ -> ⋢
    ('\u{22E4}', '\u{22E5}'), // ⋤ -> ⋥
    ('\u{22E5}', '\u{22E4}'), // ⋥ -> ⋤
    ('\u{22E6}', '\u{22E7}'), // ⋦ -> ⋧
    ('\u{22E7}', '\u{22E6}'), // ⋧ -> ⋦
    ('\u{22E8}', '\u{22E9}'), // ⋨ -> ⋩
    ('\u{22E9}', '\u{22E8}'), // ⋩ -> ⋨
    ('\u{22EA}', '\u{22EB}'), // ⋪ -> ⋫
    ('\u{22EB}', '\u{22EA}'), // ⋫ -> ⋪
    ('\u{22EC}', '\u{22ED}'), // ⋬ -> ⋭
    ('\u{22ED}', '\u{22EC}'), // ⋭ -> ⋬
    ('\u{22F0}', '\u{22F1}'), // ⋰ -> ⋱
    ('\u{22F1}', '\u{22F0}'), // ⋱ -> ⋰
    ('\u{22F2}', '\u{22FA}'), // ⋲ -> ⋺
    ('\u{22F3}', '\u{22FB}'), // ⋳ -> ⋻
    ('\u{22F4}', '\u{22FC}'), // ⋴ -> ⋼
    ('\u{22F6}', '\u{22FD}'), // ⋶ -> ⋽
    ('\u{22F7}', '\u{22FE}'), // ⋷ -> ⋾
    ('\u{22FA}', '\u{22F2}'), // ⋺ -> ⋲
    ('\u{22FB}', '\u{22F3}'), // ⋻ -> ⋳
    ('\u{22FC}', '\u{22F4}'), // ⋼ -> ⋴
    ('\u{22FD}', '\u{22F6}'), // ⋽ -> ⋶
    ('\u{22FE}', '\u{22F7}'), // ⋾ -> ⋷
    ('\u{2308}', '\u{2309}'), // ⌈ -> ⌉
    ('\u{2309}', '\u{2308}'), // ⌉ -> ⌈
    ('\u{230A}', '\u{230B}'), // ⌊ -> ⌋
    ('\u{230B}', '\u{230A}'), // ⌋ -> ⌊
    ('\u{2329}', '\u{232A}'), // 〈 -> 〉
    ('\u{232A}', '\u{2329}'), // 〉 -> 〈
    ('\u{2768}', '\u{2769}'), // ❨ -> ❩
    ('\u{2769}', '\u{2768}'), // ❩ -> ❨
    ('\u{276A}', '\u{276B}'), // ❪ -> ❫
    ('\u{276B}', '\u{276A}'), // ❫ -> ❪
    ('\u{276C}', '\u{276D}'), // ❬ -> ❭
    ('\u{276D}', '\u{276C}'), // ❭ -> ❬
    ('\u{276E}', '\u{276F}'), // ❮ -> ❯
    ('\u{276F}', '\u{276E}'), // ❯ -> ❮
    ('\u{2770}', '\u{2771}'), // ❰ -> ❱
    ('\u{2771}', '\u{2770}'), // ❱ -> ❰
    ('\u{2772}', '\u{2773}'), // ❲ -> ❳
    ('\u{2773}', '\u{2772}'), // ❳ -> ❲
    ('\u{2774}', '\u{2775}'), // ❴ -> ❵
    ('\u{2775}', '\u{2774}'), // ❵ -> ❴
    ('\u{27C3}', '\u{27C4}'), // ⟃ -> ⟄
    ('\u{27C4}', '\u{27C3}'), // ⟄ -> ⟃
    ('\u{27C5}', '\u{27C6}'), // ⟅ -> ⟆
    ('\u{27C6}', '\u{27C5}'), // ⟆ -> ⟅
    ('\u{27C8}', '\u{27C9}'), // ⟈ -> ⟉
    ('\u{27C9}', '\u{27C8}'), // ⟉ -> ⟈
    ('\u{27CB}', '\u{27CD}'), // ⟋ -> ⟍
    ('\u{27CD}', '\u{27CB}'), // ⟍ -> ⟋
    ('\u{27D5}', '\u{27D6}'), // ⟕ -> ⟖
    ('\u{27D6}', '\u{27D5}'), // ⟖ -> ⟕
    ('\u{27DC}', '\u{22B8}'), // ⟜ -> ⊸
    ('\u{27DD}', '\u{27DE}'), // ⟝ -> ⟞
    ('\u{27DE}', '\u{27DD}'), // ⟞ -> ⟝
    ('\u{27E2}', '\u{27E3}'), // ⟢ -> ⟣
    ('\u{27E3}', '\u{27E2}'), // ⟣ -> ⟢
    ('\u{27E4}', '\u{27E5}'), // ⟤ -> ⟥
    ('\u{27E5}', '\u{27E4}'), // ⟥ -> ⟤
    ('\u{27E6}', '\u{27E7}'), // ⟦ -> ⟧
    ('\u{27E7}', '\u{27E6}'), // ⟧ -> ⟦
    ('\u{27E8}', '\u{27E9}'), // ⟨ -> ⟩
    ('\u{27E9}', '\u{27E8}'), // ⟩ -> ⟨
    ('\u{27EA}', '\u{27EB}'), // ⟪ -> ⟫
    ('\u{27EB}', '\u{27EA}'), // ⟫ -> ⟪
    ('\u{27EC}', '\u{27ED}'), // ⟬ -> ⟭
    ('\u{27ED}', '\u{27EC}'), // ⟭ -> ⟬
    ('\u{27EE}', '\u{27EF}'), // ⟮ -> ⟯
    ('\u{27EF}', '\u{27EE}'), // ⟯ -> ⟮
    ('\u{2983}', '\u{2984}'), // ⦃ -> ⦄
    ('\u{2984}', '\u{2983}'), // ⦄ -> ⦃
    ('\u{2985}', '\u{2986}'), // ⦅ -> ⦆
    ('\u{2986}', '\u{2985}'), // ⦆ -> ⦅
    ('\u{2987}', '\u{2988}'), // ⦇ -> ⦈
    ('\u{2988}', '\u{2987}'), // ⦈ -> ⦇
    ('\u{2989}', '\u{298A}'), // ⦉ -> ⦊
    ('\u{298A}', '\u{2989}'), // ⦊ -> ⦉
    ('\u{298B}', '\u{298C}'), // ⦋ -> ⦌
    ('\u{298C}', '\u{298B}'), // ⦌ -> ⦋
    ('\u{298D}', '\u{2990}'), // ⦍ -> ⦐
    ('\u{298E}', '\u{298F}'), // ⦎ -> ⦏
    ('\u{298F}', '\u{298E}'), // ⦏ -> ⦎
    ('\u{2990}', '\u{298D}'), // ⦐ -> ⦍
    ('\u{2991}', '\u{2992}'), // ⦑ -> ⦒
    ('\u{2992}', '\u{2991}'), // ⦒ -> ⦑
    ('\u{2993}', '\u{2994}'), // ⦓ -> ⦔
    ('\u{2994}', '\u{2993}'), // ⦔ -> ⦓
    ('\u{2995}', '\u{2996}'), // ⦕ -> ⦖
    ('\u{2996}', '\u{2995}'), // ⦖ -> ⦕
    ('\u{2997}', '\u{2998}'), // ⦗ -> ⦘
    ('\u{2998}', '\u{2997}'), // ⦘ -> ⦗
    ('\u{299B}', '\u{2221}'), // ⦛ -> ∡
    ('\u{29A0}', '\u{2222}'), // ⦠ -> ∢
    ('\u{29A3}', '\u{2220}'), // ⦣ -> ∠
    ('\u{29B8}', '\u{2298}'), // ⦸ -> ⊘
    ('\u{29C0}', '\u{29C1}'), // ⧀ -> ⧁
    ('\u{29C1}', '\u{29C0}'), // ⧁ -> ⧀
    ('\u{29C4}', '\u{29C5}'), // ⧄ -> ⧅
    ('\u{29C5}', '\u{29C4}'), // ⧅ -> ⧄
    ('\u{29CF}', '\u{29D0}'), // ⧏ -> ⧐
    ('\u{29D0}', '\u{29CF}'), // ⧐ -> ⧏
    ('\u{29D1}', '\u{29D2}'), // ⧑ -> ⧒
    ('\u{29D2}', '\u{29D1}'), // ⧒ -> ⧑
    ('\u{29D4}', '\u{29D5}'), // ⧔ -> ⧕
    ('\u{29D5}', '\u{29D4}'), // ⧕ -> ⧔
    ('\u{29D8}', '\u{29D9}'), // ⧘ -> ⧙
    ('\u{29D9}', '\u{29D8}'), // ⧙ -> ⧘
    ('\u{29DA}', '\u{29DB}'), // ⧚ -> ⧛
    ('\u{29DB}', '\u{29DA}'), // ⧛ -> ⧚
    ('\u{29F5}', '\u{2215}'), // ⧵ -> ∕
    ('\u{29F8}', '\u{29F9}'), // ⧸ -> ⧹
    ('\u{29F9}', '\u{29F8}'), // ⧹ -> ⧸
    ('\u{29FC}', '\u{29FD}'), // ⧼ -> ⧽
    ('\u{29FD}', '\u{29FC}'), // ⧽ -> ⧼
    ('\u{2A2B}', '\u{2A2C}'), // ⨫ -> ⨬
    ('\u{2A2C}', '\u{2A2B}'), // ⨬ -> ⨫
    ('\u{2A2D}', '\u{2A2E}'), // ⨭ -> ⨮
    ('\u{2A2E}', '\u{2A2D}'), // ⨮ -> ⨭
    ('\u{2A34}', '\u{2A35}'), // ⨴ -> ⨵
    ('\u{2A35}', '\u{2A34}'), // ⨵ -> ⨴
    ('\u{2A3C}', '\u{2A3D}'), // ⨼ -> ⨽
    ('\u{2A3D}', '\u{2A3C}'), // ⨽ -> ⨼
    ('\u{2A64}', '\u{2A65}'), // ⩤ -> ⩥
    ('\u{2A65}', '\u{2A64}'), // ⩥ -> ⩤
    ('\u{2A79}', '\u{2A7A}'), // ⩹ -> ⩺
    ('\u{2A7A}', '\u{2A79}'), // ⩺ -> ⩹
    ('\u{2A7B}', '\u{2A7C}'), // ⩻ -> ⩼
    ('\u{2A7C}', '\u{2A7B}'), // ⩼ -> ⩻
    ('\u{2A7D}', '\u{2A7E}'), // ⩽ -> ⩾
    ('\u{2A7E}', '\u{2A7D}'), // ⩾ -> ⩽
    ('\u{2A7F}', '\u{2A80}'), // ⩿ -> ⪀
    ('\u{2A80}', '\u{2A7F}'), // ⪀ -> ⩿
    ('\u{2A81}', '\u{2A82}'), // ⪁ -> ⪂
    ('\u{2A82}', '\u{2A81}'), // ⪂ -> ⪁
    ('\u{2A83}', '\u{2A84}'), // ⪃ -> ⪄
    ('\u{2A84}', '\u{2A83}'), // ⪄ -> ⪃
    ('\u{2A85}', '\u{2A86}'), // ⪅ -> ⪆
    ('\u{2A86}', '\u{2A85}'), // ⪆ -> ⪅
    ('\u{2A87}', '\u{2A88}'), // ⪇ -> ⪈
    ('\u{2A88}', '\u{2A87}'), // ⪈ -> ⪇
    ('\u{2A89}', '\u{2A8A}'), // ⪉ -> ⪊
    ('\u{2A8A}', '\u{2A89}'), // ⪊ -> ⪉
    ('\u{2A8B}', '\u{2A8C}'), // ⪋ -> ⪌
    ('\u{2A8C}', '\u{2A8B}'), // ⪌ -> ⪋
    ('\u{2A8D}', '\u{2A8E}'), // ⪍ -> ⪎
    ('\u{2A8E}', '\u{2A8D}'), // ⪎ -> ⪍
    ('\u{2A8F}', '\u{2A90}'), // ⪏ -> ⪐
    ('\u{2A90}', '\u{2A8F}'), // ⪐ -> ⪏
    ('\u{2A91}', '\u{2A92}'), // ⪑ -> ⪒
    ('\u{2A92}', '\u{2A91}'), // ⪒ -> ⪑
    ('\u{2A93}', '\u{2A94}'), // ⪓ -> ⪔
    ('\u{2A94}', '\u{2A93}'), // ⪔ -> ⪓
    ('\u{2A95}', '\u{2A96}'), // ⪕ -> ⪖
    ('\u{2A96}', '\u{2A95}'), // ⪖ -> ⪕
    ('\u{2A97}', '\u{2A98}'), // ⪗ -> ⪘
    ('\u{2A98}', '\u{2A97}'), // ⪘ -> ⪗
    ('\u{2A99}', '\u{2A9A}'), // ⪙ -> ⪚
    ('\u{2A9A}', '\u{2A99}'), // ⪚ -> ⪙
    ('\u{2A9B}', '\u{2A9C}'), // ⪛ -> ⪜
    ('\u{2A9C}', '\u{2A9B}'), // ⪜ -> ⪛
    ('\u{2A9D}', '\u{2A9E}'), // ⪝ -> ⪞
    ('\u{2A9E}', '\u{2A9D}'), // ⪞ -> ⪝
    ('\u{2A9F}', '\u{2AA0}'), // ⪟ -> ⪠
    ('\u{2AA0}', '\u{2A9F}'), // ⪠ -> ⪟
    ('\u{2AA1}', '\u{2AA2}'), // ⪡ -> ⪢
    ('\u{2AA2}', '\u{2AA1}'), // ⪢ -> ⪡
    ('\u{2AA6}', '\u{2AA7}'), // ⪦ -> ⪧
    ('\u{2AA7}', '\u{2AA6}'), // ⪧ -> ⪦
    ('\u{2AA8}', '\u{2AA9}'), // ⪨ -> ⪩
    ('\u{2AA9}', '\u{2AA8}'), // ⪩ -> ⪨
    ('\u{2AAA}', '\u{2AAB}'), // ⪪ -> ⪫
    ('\u{2AAB}', '\u{2AAA}'), // ⪫ -> ⪪
    ('\u{2AAC}', '\u{2AAD}'), // ⪬ -> ⪭
    ('\u{2AAD}', '\u{2AAC}'), // ⪭ -> ⪬
    ('\u{2AAF}', '\u{2AB0}'), // ⪯ -> ⪰
    ('\u{2AB0}', '\u{2AAF}'), // ⪰ -> ⪯
    ('\u{2AB3}', '\u{2AB4}'), // ⪳ -> ⪴
    ('\u{2AB4}', '\u{2AB3}'), // ⪴ -> ⪳
    ('\u{2ABB}', '\u{2ABC}'), // ⪻ -> ⪼
    ('\u{2ABC}', '\u{2ABB}'), // ⪼ -> ⪻
    ('\u{2ABD}', '\u{2ABE}'), // ⪽ -> ⪾
    ('\u{2ABE}', '\u{2ABD}'), // ⪾ -> ⪽
    ('\u{2ABF}', '\u{2AC0}'), // ⪿ -> ⫀
    ('\u{2AC0}', '\u{2ABF}'), // ⫀ -> ⪿
    ('\u{2AC1}', '\u{2AC2}'), // ⫁ -> ⫂
    ('\u{2AC2}', '\u{2AC1}'), // ⫂ -> ⫁
    ('\u{2AC3}', '\u{2AC4}'), // ⫃ -> ⫄
    ('\u{2AC4}', '\u{2AC3}'), // ⫄ -> ⫃
    ('\u{2AC5}', '\u{2AC6}'), // ⫅ -> ⫆
    ('\u{2AC6}', '\u{2AC5}'), // ⫆ -> ⫅
    ('\u{2ACD}', '\u{2ACE}'), // ⫍ -> ⫎
    ('\u{2ACE}', '\u{2ACD}'), // ⫎ -> ⫍
    ('\u{2ACF}', '\u{2AD0}'), // ⫏ -> ⫐
    ('\u{2AD0}', '\u{2ACF}'), // ⫐ -> ⫏
    ('\u{2AD1}', '\u{2AD2}'), // ⫑ -> ⫒
    ('\u{2AD2}', '\u{2AD1}'), // ⫒ -> ⫑
    ('\u{2AD3}', '\u{2AD4}'), // ⫓ -> ⫔
    ('\u{2AD4}', '\u{2AD3}'), // ⫔ -> ⫓
    ('\u{2AD5}', '\u{2AD6}'), // ⫕ -> ⫖
    ('\u{2AD6}', '\u{2AD5}'), // ⫖ -> ⫕
    ('\u{2ADE}', '\u{22A6}'), // ⫞ -> ⊦
    ('\u{2AE3}', '\u{22A9}'), // ⫣ -> ⊩
    ('\u{2AE4}', '\u{22A8}'), // ⫤ -> ⊨
    ('\u{2AE5}', '\u{22AB}'), // ⫥ -> ⊫
    ('\u{2AEC}', '\u{2AED}'), // ⫬ -> ⫭
    ('\u{2AED}', '\u{2AEC}'), // ⫭ -> ⫬
    ('\u{2AEE}', '\u{2224}'), // ⫮ -> ∤
    ('\u{2AF7}', '\u{2AF8}'), // ⫷ -> ⫸
    ('\u{2AF8}', '\u{2AF7}'), // ⫸ -> ⫷
    ('\u{2AF9}', '\u{2AFA}'), // ⫹ -> ⫺
    ('\u{2AFA}', '\u{2AF9}'), // ⫺ -> ⫹
    ('\u{2BFE}', '\u{221F}'), // ⯾ -> ∟
    ('\u{2E02}', '\u{2E03}'), // ⸂ -> ⸃
    ('\u{2E03}', '\u{2E02}'), // ⸃ -> ⸂
    ('\u{2E04}', '\u{2E05}'), // ⸄ -> ⸅
    ('\u{2E05}', '\u{2E04}'), // ⸅ -> ⸄
    ('\u{2E09}', '\u{2E0A}'), // ⸉ -> ⸊
    ('\u{2E0A}', '\u{2E09}'), // ⸊ -> ⸉
    ('\u{2E0C}', '\u{2E0D}'), // ⸌ -> ⸍
    ('\u{2E0D}', '\u{2E0C}'), // ⸍ -> ⸌
    ('\u{2E1C}', '\u{2E1D}'), // ⸜ -> ⸝
    ('\u{2E1D}', '\u{2E1C}'), // ⸝ -> ⸜
    ('\u{2E20}', '\u{2E21}'), // ⸠ -> ⸡
    ('\u{2E21}', '\u{2E20}'), // ⸡ -> ⸠
    ('\u{2E22}', '\u{2E23}'), // ⸢ -> ⸣
    ('\u{2E23}', '\u{2E22}'), // ⸣ -> ⸢
    ('\u{2E24}', '\u{2E25}'), // ⸤ -> ⸥
    ('\u{2E25}', '\u{2E24}'), // ⸥ -> ⸤
    ('\u{2E26}', '\u{2E27}'), // ⸦ -> ⸧
    ('\u{2E27}', '\u{2E26}'), // ⸧ -> ⸦
    ('\u{2E28}', '\u{2E29}'), // ⸨ -> ⸩
    ('\u{2E29}', '\u{2E28}'), // ⸩ -> ⸨
    ('\u{2E55}', '\u{2E56}'), // ⹕ -> ⹖
    ('\u{2E56}', '\u{2E55}'), // ⹖ -> ⹕
    ('\u{2E57}', '\u{2E58}'), // ⹗ -> ⹘
    ('\u{2E58}', '\u{2E57}'), // ⹘ -> ⹗
    ('\u{2E59}', '\u{2E5A}'), // ⹙ -> ⹚
    ('\u{2E5A}', '\u{2E59}'), // ⹚ -> ⹙
    ('\u{2E5B}', '\u{2E5C}'), // ⹛ -> ⹜
    ('\u{2E5C}', '\u{2E5B}'), // ⹜ -> ⹛
    ('\u{3008}', '\u{3009}'), // 〈 -> 〉
    ('\u{3009}', '\u{3008}'), // 〉 -> 〈
    ('\u{300A}', '\u{300B}'), // 《 -> 》
    ('\u{300B}', '\u{300A}'), // 》 -> 《
    ('\u{300C}', '\u{300D}'), // 「 -> 」
    ('\u{300D}', '\u{300C}'), // 」 -> 「
    ('\u{300E}', '\u{300F}'), // 『 -> 』
    ('\u{300F}', '\u{300E}'), // 』 -> 『
    ('\u{3010}', '\u{3011}'), // 【 -> 】
    ('\u{3011}', '\u{3010}'), // 】 -> 【
    ('\u{3014}', '\u{3015}'), // 〔 -> 〕
    ('\u{3015}', '\u{3014}'), // 〕 -> 〔
    ('\u{3016}', '\u{3017}'), // 〖 -> 〗
    ('\u{3017}', '\u{3016}'), // 〗 -> 〖
    ('\u{3018}', '\u{3019}'), // 〘 -> 〙
    ('\u{3019}', '\u{3018}'), // 〙 -> 〘
    ('\u{301A}', '\u{301B}'), // 〚 -> 〛
    ('\u{301B}', '\u{301A}'), // 〛 -> 〚
    ('\u{FD3E}', '\u{FD3F}'), // ﴾ -> ﴿
    ('\u{FD3F}', '\u{FD3E}'), // ﴿ -> ﴾
    ('\u{FE59}', '\u{FE5A}'), // ﹙ -> ﹚
    ('\u{FE5A}', '\u{FE59}'), // ﹚ -> ﹙
    ('\u{FE5B}', '\u{FE5C}'), // ﹛ -> ﹜
    ('\u{FE5C}', '\u{FE5B}'), // ﹜ -> ﹛
    ('\u{FE5D}', '\u{FE5E}'), // ﹝ -> ﹞
    ('\u{FE5E}', '\u{FE5D}'), // ﹞ -> ﹝
    ('\u{FE64}', '\u{FE65}'), // ﹤ -> ﹥
    ('\u{FE65}', '\u{FE64}'), // ﹥ -> ﹤
    ('\u{FF08}', '\u{FF09}'), // （ -> ）
    ('\u{FF09}', '\u{FF08}'), // ） -> （
    ('\u{FF1C}', '\u{FF1E}'), // ＜ -> ＞
    ('\u{FF1E}', '\u{FF1C}'), // ＞ -> ＜
    ('\u{FF3B}', '\u{FF3D}'), // ［ -> ］
    ('\u{FF3D}', '\u{FF3B}'), // ］ -> ［
    ('\u{FF5B}', '\u{FF5D}'), // ｛ -> ｝
    ('\u{FF5D}', '\u{FF5B}'), // ｝ -> ｛
    ('\u{FF5F}', '\u{FF60}'), // ｟ -> ｠
    ('\u{FF60}', '\u{FF5F}'), // ｠ -> ｟
    ('\u{FF62}', '\u{FF63}'), // ｢ -> ｣
    ('\u{FF63}', '\u{FF62}'), // ｣ -> ｢
];

/// Characters with `Bidi_Mirrored = Yes` that have NO best-fit Unicode mirrored character
/// (font/renderer should mirror the glyph outline geometrically in RTL contexts).
static MIRRORED_NO_BEST_FIT: &[char] = &[
    '\u{2140}', // ⅀ Double-Struck N-Ary Summation
    '\u{2201}', // ∁ Complement
    '\u{2202}', // ∂ Partial Differential
    '\u{2203}', // ∃ There Exists
    '\u{2204}', // ∄ There Does Not Exist
    '\u{2211}', // ∑ N-Ary Summation
    '\u{2216}', // ∖ Set Minus
    '\u{221A}', // √ Square Root
    '\u{221B}', // ∛ Cube Root
    '\u{221C}', // ∜ Fourth Root
    '\u{221D}', // ∝ Proportional To
    '\u{222B}', // ∫ Integral
    '\u{222C}', // ∬ Double Integral
    '\u{222D}', // ∭ Triple Integral
    '\u{222E}', // ∮ Contour Integral
    '\u{222F}', // ∯ Surface Integral
    '\u{2230}', // ∰ Volume Integral
    '\u{2231}', // ∱ Clockwise Integral
    '\u{2232}', // ∲ Clockwise Contour Integral
    '\u{2233}', // ∳ Anticlockwise Contour Integral
    '\u{2239}', // ∹ Excess
    '\u{223B}', // ∻ Homothetic
    '\u{223E}', // ∾ Inverted Lazy S
    '\u{223F}', // ∿ Sine Wave
    '\u{2240}', // ≀ Wreath Product
    '\u{2241}', // ≁ Not Tilde
    '\u{2242}', // ≂ Minus Tilde
    '\u{2244}', // ≄ Not Asymptotically Equal To
    '\u{2246}', // ≆ Approximately But Not Actually Equal To
    '\u{2247}', // ≇ Neither Approximately Nor Actually Equal To
    '\u{2248}', // ≈ Almost Equal To
    '\u{2249}', // ≉ Not Almost Equal To
    '\u{224A}', // ≊ Almost Equal Or Equal To
    '\u{224B}', // ≋ Triple Tilde
    '\u{2260}', // ≠ Not Equal To
    '\u{2262}', // ≢ Not Identical To
    '\u{22AC}', // ⊬ Does Not Prove
    '\u{22AD}', // ⊭ Not True
    '\u{22AE}', // ⊮ Does Not Force
    '\u{22AF}', // ⊯ Negated Double Vertical Bar Double Right Turnstile
    '\u{2A0C}', // ⨌ Quadruple Integral Operator
    '\u{2A0D}', // ⨍ Finite Part Integral
    '\u{2A0E}', // ⨎ Integral With Double Stroke
    '\u{2A0F}', // ⨏ Integral Average With Slash
];

/// Look up the exact mirrored glyph character for `ch` from `BidiMirroring.txt`.
#[inline]
pub fn lookup_bidi_mirror(ch: char) -> Option<char> {
    BIDI_MIRROR_TABLE
        .binary_search_by_key(&ch, |&(src, _)| src)
        .ok()
        .map(|idx| BIDI_MIRROR_TABLE[idx].1)
}

/// Returns `true` if `ch` has `Bidi_Mirrored = Yes` (either exact substitution or
/// geometric-mirror-only mathematical operator).
#[inline]
pub fn is_bidi_mirrored(ch: char) -> bool {
    lookup_bidi_mirror(ch).is_some() || is_bidi_mirrored_no_best_fit(ch)
}

/// Returns `true` if `ch` has `Bidi_Mirrored = Yes` with no best-fit mirrored codepoint
/// (requiring geometric horizontal glyph flipping in RTL math/typesetting).
#[inline]
pub fn is_bidi_mirrored_no_best_fit(ch: char) -> bool {
    MIRRORED_NO_BEST_FIT.binary_search(&ch).is_ok()
}

/// Return the mirrored counterpart of `ch` if one exists, otherwise `ch` unchanged.
#[inline]
pub fn mirror_char(ch: char) -> char {
    lookup_bidi_mirror(ch).unwrap_or(ch)
}

/// Apply `mirror_char` to every character in `text`.
pub fn mirror_str(text: &str) -> String {
    text.chars().map(mirror_char).collect()
}

// ============================================================================
// Script Helpers, Histograms & Footprint Diagnostics
// ============================================================================

/// Returns `true` if `ch` belongs to a strong right-to-left script (`R` or `AL`).
#[inline]
pub fn is_rtl_script_char(ch: char) -> bool {
    bidi_class(ch).is_strong_rtl()
}

/// Returns `true` if `text` contains any strong RTL character or explicit RTL control.
pub fn contains_rtl_script(text: &str) -> bool {
    text.chars().any(|ch| {
        let c = bidi_class(ch);
        c.is_strong_rtl() || matches!(c, BidiClass::RLE | BidiClass::RLO | BidiClass::RLI)
    })
}

/// Per-class frequency histogram over all 23 UAX #9 classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BidiClassHistogram {
    pub counts: [usize; BidiClass::COUNT],
    pub total: usize,
}

impl Default for BidiClassHistogram {
    fn default() -> Self {
        Self {
            counts: [0; BidiClass::COUNT],
            total: 0,
        }
    }
}

impl BidiClassHistogram {
    /// Count of occurrences of `class`.
    #[inline]
    pub const fn count(&self, class: BidiClass) -> usize {
        self.counts[class.to_u8() as usize]
    }

    /// Number of strong LTR (`L`) characters.
    #[inline]
    pub const fn strong_ltr_count(&self) -> usize {
        self.count(BidiClass::L)
    }

    /// Number of strong RTL (`R` + `AL`) characters.
    #[inline]
    pub const fn strong_rtl_count(&self) -> usize {
        self.count(BidiClass::R) + self.count(BidiClass::AL)
    }

    /// Number of numeric characters (`EN` + `AN`).
    #[inline]
    pub const fn numeric_count(&self) -> usize {
        self.count(BidiClass::EN) + self.count(BidiClass::AN)
    }

    /// Number of explicit directional formatting controls.
    #[inline]
    pub const fn explicit_control_count(&self) -> usize {
        self.count(BidiClass::LRE)
            + self.count(BidiClass::LRO)
            + self.count(BidiClass::RLE)
            + self.count(BidiClass::RLO)
            + self.count(BidiClass::PDF)
            + self.count(BidiClass::LRI)
            + self.count(BidiClass::RLI)
            + self.count(BidiClass::FSI)
            + self.count(BidiClass::PDI)
    }
}

/// Compute a 23-class [`BidiClassHistogram`] over `text`.
pub fn histogram_bidi_classes(text: &str) -> BidiClassHistogram {
    let mut hist = BidiClassHistogram::default();
    for ch in text.chars() {
        let idx = bidi_class(ch).to_u8() as usize;
        hist.counts[idx] += 1;
        hist.total += 1;
    }
    hist
}

/// Static memory footprint report for the bit-packed UAX #9 tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BidiTableStats {
    pub packed_slab_count: usize,
    pub slab_bytes: usize,
    pub page_index_bytes: usize,
    pub bracket_entry_count: usize,
    pub mirror_entry_count: usize,
    pub supplementary_range_count: usize,
    pub total_footprint_bytes: usize,
}

/// Inspect the static footprint and entry counts of all UAX #9 lookup tables.
pub fn table_stats() -> BidiTableStats {
    let slab_bytes = PACKED_SLAB_COUNT * SLAB_BYTES;
    let page_index_bytes = BMP_PAGE_COUNT;
    let bracket_entry_count = PAIRED_BRACKET_TABLE.len();
    let mirror_entry_count = BIDI_MIRROR_TABLE.len();
    let supplementary_range_count = SUPPLEMENTARY_RANGES.len();
    let total_footprint_bytes = slab_bytes
        + page_index_bytes
        + std::mem::size_of_val(PAIRED_BRACKET_TABLE)
        + std::mem::size_of_val(BIDI_MIRROR_TABLE)
        + std::mem::size_of_val(SUPPLEMENTARY_RANGES)
        + std::mem::size_of_val(MIRRORED_NO_BEST_FIT);
    BidiTableStats {
        packed_slab_count: PACKED_SLAB_COUNT,
        slab_bytes,
        page_index_bytes,
        bracket_entry_count,
        mirror_entry_count,
        supplementary_range_count,
        total_footprint_bytes,
    }
}
