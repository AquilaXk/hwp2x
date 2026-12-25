//! Bidirectional Korean RTF 1.9 (`\ansicpg949`) Bridge.
//!
//! - [`parse_rtf`]: Full group-stack RTF 1.9 parser supporting `\fonttbl`, `\colortbl`,
//!   `\info`, `\ansicpg949` CP949 hex escapes (`\'xx\'yy`), signed 16-bit Unicode `\uN` +
//!   `\ucN` fallback skipping, character/paragraph formatting, headings, hyperlinks,
//!   footnotes, headers/footers, tables (`\trowd`/`\cellx`/`\intbl`/`\cell`/`\row` with
//!   borders, shading, and merges), and hex-encoded PNG/JPEG `\pict` images.
//! - [`export_rtf`]: Deterministic RTF 1.9 emitter encoding Korean text with both `\uN`
//!   Unicode escapes and authentic CP949 (`\ansicpg949`) fallback bytes.

use crate::error::{Hwp2xError, Result};
use crate::interop::{
    detect_image_dimensions_px, detect_image_ext, ensure_border_fill, ensure_char_shape,
    ensure_font, ensure_para_shape, push_bin_data,
};
use crate::model::{
    Alignment, ApplyPageTarget, BorderEdge, BorderFill, BorderLineKind, CharShape, ColumnDef,
    DocInfo, Document, DocumentFormat, DocumentSummary, DocumentVersion, FieldControl, FieldKind,
    FootnoteObject, HeaderFooter, HeadingKind, InlineControl, PageDef, ParaShape, Paragraph,
    PictureObject, Run, Section, Table, TableCell, TablePageBreak, TableRow, TextWrapMode,
    UnderlineKind, VerticalAlign,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use std::collections::BTreeMap;

const TWIP_TO_HWP: i32 = 5;

#[inline]
fn twips_to_hwp(twips: i32) -> HwpUnit {
    HwpUnit::new(twips.saturating_mul(TWIP_TO_HWP))
}

#[inline]
fn hwp_to_twips(u: HwpUnit) -> i32 {
    (f64::from(u.raw()) / f64::from(TWIP_TO_HWP)).round() as i32
}

// ─────────────────────────────────────────────────────────────────────────────
// CP949 (KS X 1001 + Unified Hangul Code) Codec
// ─────────────────────────────────────────────────────────────────────────────

/// 11,172-bit mask over `U+AC00..=U+D7A3` marking the 2,350 KS X 1001 Hangul syllables
/// (`0xB0A1..=0xC8FE`). The remaining 8,822 clear bits map in exact Unicode order to UHC
/// slots (`0x8141..=0xC652`).
const KS_HANGUL_BITS: [u64; 175] = [
    0x1303b0113eff0793,
    0x0593000011102801,
    0x3b019703b0111e7b,
    0x306b959300a01112,
    0x113032011102b051,
    0xb879300a011102b0,
    0x0080001030011306,
    0x93000011100b0113,
    0x0593000000102b03,
    0x3b011323b051746b,
    0x7000000000001030,
    0x111029001303b011,
    0xb015300000012180,
    0x020000303001030e,
    0x1300000010230111,
    0x0113030010106b81,
    0x0000010030111013,
    0x3000000022b85530,
    0x113afb079702b011,
    0x00000021011303b0,
    0x03b011383b0d1b00,
    0x1300000111330113,
    0x00000100111c2b05,
    0x2a011300b0111000,
    0x1010000102b01930,
    0x1030030111000000,
    0x0011146b07130230,
    0x8fb8f9742b051300,
    0x00000000103b0113,
    0x01134ab0d9700000,
    0x000011030011103b,
    0x100001112ab15930,
    0x00100b0111010000,
    0x0000102b01130000,
    0x02a0111020000101,
    0x0102b05930210111,
    0x011307b019300000,
    0x00000003b011383b,
    0x383b0d1300000000,
    0x000010000103b011,
    0x0010102001130000,
    0x0000011000000100,
    0x0002181130000000,
    0x0111000000100000,
    0x0b01930000000023,
    0x302b011100301110,
    0x01303b0113c7b011,
    0xb011300000000280,
    0x03b011302b011383,
    0x1102b011300a0011,
    0x0111010000002000,
    0x2b011302a011102b,
    0x3000000101000010,
    0x11302b0113029011,
    0xb0113000000066b0,
    0x07b0113a6b07d302,
    0x1300000000200103,
    0x011303b011386b05,
    0x2b051b00000010b8,
    0x1000000003000110,
    0x79700a011102a011,
    0x0000100a0111a2b0,
    0x0090111000011100,
    0x9300000000090111,
    0x011322b0f9f2bb05,
    0x000000002001323b,
    0x303b019306b05930,
    0x117000001123a011,
    0x00001010001102b0,
    0x0000011003011301,
    0x01010010162b0793,
    0x0111020011300000,
    0x00000000b0113029,
    0x383b05130eb05130,
    0x000001000303b011,
    0x0000103901930000,
    0x000000003b000302,
    0x0000000000230113,
    0x0001000000100000,
    0x0000000290113020,
    0x1000000000000000,
    0x0000030111020000,
    0xb079b02b01130000,
    0x02b011303b011323,
    0x1343b0d9f0210111,
    0x011103b011303b01,
    0x20011322b0517020,
    0x300b011101901110,
    0x0016ab019302b011,
    0xb011302101130100,
    0x02b0313029010302,
    0x1b42b81930000000,
    0x0000033011383301,
    0x3305130000000020,
    0x0000000000001110,
    0x0130230593000001,
    0x3011101000010100,
    0x0230113000000100,
    0x1100000010100001,
    0x8513020000000000,
    0x2b01130010111003,
    0x303b011363b87730,
    0x7b30020111a2b091,
    0xf0d1702b011357f0,
    0x0ab971301b0111e3,
    0x13029001303b0113,
    0x071302b011302b01,
    0x230113033011302b,
    0x30ab011302b01130,
    0x7130090111feb411,
    0xb011307b05d347b8,
    0x0000111021015303,
    0x1102b011306b0513,
    0x0513000000103301,
    0x30000102a01038eb,
    0x3020001302b01110,
    0x001010000102b071,
    0x1011100b01130000,
    0x000000002b011300,
    0x1303b095366b0593,
    0x0000020001103b01,
    0x20000103b0113000,
    0x3000000001000010,
    0x00101001030ab011,
    0x0000000301110100,
    0x0300001023011302,
    0x0100000010000000,
    0x0000029000100000,
    0x7b01538630113000,
    0x0021015103b01130,
    0x11303b0113000000,
    0x00011010001102b0,
    0x020011102b011302,
    0x0102b01110000000,
    0x000102b011300100,
    0x2b01110000011010,
    0x002b011302101110,
    0x11302b0393000000,
    0x0000303b011302b0,
    0x03b0193000000002,
    0x0103b011102b0113,
    0x011302b011300000,
    0x0001010200001021,
    0x102b011300000010,
    0x1130200001020011,
    0x30113001011102b0,
    0x02b0113000000002,
    0x0103b011303b0313,
    0x0513000000002000,
    0x10001102b011303b,
    0x142b011300000110,
    0x0110000001000001,
    0xb011300000010280,
    0x0000001010000102,
    0x9302101110230113,
    0x0113003011100b05,
    0x3b011323b051702b,
    0x3000000000000030,
    0x11102b011303b011,
    0xb011300a01010330,
    0x0000000020000102,
    0x9300a01110000011,
    0x0000020000102b05,
    0x2901110090111000,
    0x3000000000b01110,
    0x11302b211302b011,
    0x00000020000103b0,
    0x02b011302b051300,
    0x13002011103b0113,
    0x0013028011322b21,
    0x0a011102a0113028,
    0x3021011102921130,
    0x11302b0113020011,
    0x3011122b03d30290,
    0x000000002b011302,
];

/// KS X 1001 rows `0xA1..=0xAC` (symbols, punctuation, Korean Jamo, Greek, box drawing,
/// fullwidth ASCII, Hiragana, Katakana, Cyrillic), sorted by `(b1 << 8) | b2`.
const KS_SYMBOLS: &[(u16, u16)] = &[
    (0xa1a1, 0x3000),
    (0xa1a2, 0x3001),
    (0xa1a3, 0x3002),
    (0xa1a4, 0x00b7),
    (0xa1a5, 0x2025),
    (0xa1a6, 0x2026),
    (0xa1a7, 0x00a8),
    (0xa1a8, 0x3003),
    (0xa1a9, 0x00ad),
    (0xa1aa, 0x2015),
    (0xa1ab, 0x2225),
    (0xa1ac, 0xff3c),
    (0xa1ad, 0x223c),
    (0xa1ae, 0x2018),
    (0xa1af, 0x2019),
    (0xa1b0, 0x201c),
    (0xa1b1, 0x201d),
    (0xa1b2, 0x3014),
    (0xa1b3, 0x3015),
    (0xa1b4, 0x3008),
    (0xa1b5, 0x3009),
    (0xa1b6, 0x300a),
    (0xa1b7, 0x300b),
    (0xa1b8, 0x300c),
    (0xa1b9, 0x300d),
    (0xa1ba, 0x300e),
    (0xa1bb, 0x300f),
    (0xa1bc, 0x3010),
    (0xa1bd, 0x3011),
    (0xa1be, 0x00b1),
    (0xa1bf, 0x00d7),
    (0xa1c0, 0x00f7),
    (0xa1c1, 0x2260),
    (0xa1c2, 0x2264),
    (0xa1c3, 0x2265),
    (0xa1c4, 0x221e),
    (0xa1c5, 0x2234),
    (0xa1c6, 0x00b0),
    (0xa1c7, 0x2032),
    (0xa1c8, 0x2033),
    (0xa1c9, 0x2103),
    (0xa1ca, 0x212b),
    (0xa1cb, 0xffe0),
    (0xa1cc, 0xffe1),
    (0xa1cd, 0xffe5),
    (0xa1ce, 0x2642),
    (0xa1cf, 0x2640),
    (0xa1d0, 0x2220),
    (0xa1d1, 0x22a5),
    (0xa1d2, 0x2312),
    (0xa1d3, 0x2202),
    (0xa1d4, 0x2207),
    (0xa1d5, 0x2261),
    (0xa1d6, 0x2252),
    (0xa1d7, 0x00a7),
    (0xa1d8, 0x203b),
    (0xa1d9, 0x2606),
    (0xa1da, 0x2605),
    (0xa1db, 0x25cb),
    (0xa1dc, 0x25cf),
    (0xa1dd, 0x25ce),
    (0xa1de, 0x25c7),
    (0xa1df, 0x25c6),
    (0xa1e0, 0x25a1),
    (0xa1e1, 0x25a0),
    (0xa1e2, 0x25b3),
    (0xa1e3, 0x25b2),
    (0xa1e4, 0x25bd),
    (0xa1e5, 0x25bc),
    (0xa1e6, 0x2192),
    (0xa1e7, 0x2190),
    (0xa1e8, 0x2191),
    (0xa1e9, 0x2193),
    (0xa1ea, 0x2194),
    (0xa1eb, 0x3013),
    (0xa1ec, 0x226a),
    (0xa1ed, 0x226b),
    (0xa1ee, 0x221a),
    (0xa1ef, 0x223d),
    (0xa1f0, 0x221d),
    (0xa1f1, 0x2235),
    (0xa1f2, 0x222b),
    (0xa1f3, 0x222c),
    (0xa1f4, 0x2208),
    (0xa1f5, 0x220b),
    (0xa1f6, 0x2286),
    (0xa1f7, 0x2287),
    (0xa1f8, 0x2282),
    (0xa1f9, 0x2283),
    (0xa1fa, 0x222a),
    (0xa1fb, 0x2229),
    (0xa1fc, 0x2227),
    (0xa1fd, 0x2228),
    (0xa1fe, 0xffe2),
    (0xa2a1, 0x21d2),
    (0xa2a2, 0x21d4),
    (0xa2a3, 0x2200),
    (0xa2a4, 0x2203),
    (0xa2a5, 0x00b4),
    (0xa2a6, 0xff5e),
    (0xa2a7, 0x02c7),
    (0xa2a8, 0x02d8),
    (0xa2a9, 0x02dd),
    (0xa2aa, 0x02da),
    (0xa2ab, 0x02d9),
    (0xa2ac, 0x00b8),
    (0xa2ad, 0x02db),
    (0xa2ae, 0x00a1),
    (0xa2af, 0x00bf),
    (0xa2b0, 0x02d0),
    (0xa2b1, 0x222e),
    (0xa2b2, 0x2211),
    (0xa2b3, 0x220f),
    (0xa2b4, 0x00a4),
    (0xa2b5, 0x2109),
    (0xa2b6, 0x2030),
    (0xa2b7, 0x25c1),
    (0xa2b8, 0x25c0),
    (0xa2b9, 0x25b7),
    (0xa2ba, 0x25b6),
    (0xa2bb, 0x2664),
    (0xa2bc, 0x2660),
    (0xa2bd, 0x2661),
    (0xa2be, 0x2665),
    (0xa2bf, 0x2667),
    (0xa2c0, 0x2663),
    (0xa2c1, 0x2299),
    (0xa2c2, 0x25c8),
    (0xa2c3, 0x25a3),
    (0xa2c4, 0x25d0),
    (0xa2c5, 0x25d1),
    (0xa2c6, 0x2592),
    (0xa2c7, 0x25a4),
    (0xa2c8, 0x25a5),
    (0xa2c9, 0x25a8),
    (0xa2ca, 0x25a7),
    (0xa2cb, 0x25a6),
    (0xa2cc, 0x25a9),
    (0xa2cd, 0x2668),
    (0xa2ce, 0x260f),
    (0xa2cf, 0x260e),
    (0xa2d0, 0x261c),
    (0xa2d1, 0x261e),
    (0xa2d2, 0x00b6),
    (0xa2d3, 0x2020),
    (0xa2d4, 0x2021),
    (0xa2d5, 0x2195),
    (0xa2d6, 0x2197),
    (0xa2d7, 0x2199),
    (0xa2d8, 0x2196),
    (0xa2d9, 0x2198),
    (0xa2da, 0x266d),
    (0xa2db, 0x2669),
    (0xa2dc, 0x266a),
    (0xa2dd, 0x266c),
    (0xa2de, 0x327f),
    (0xa2df, 0x321c),
    (0xa2e0, 0x2116),
    (0xa2e1, 0x33c7),
    (0xa2e2, 0x2122),
    (0xa2e3, 0x33c2),
    (0xa2e4, 0x33d8),
    (0xa2e5, 0x2121),
    (0xa2e6, 0x20ac),
    (0xa2e7, 0x00ae),
    (0xa3a1, 0xff01),
    (0xa3a2, 0xff02),
    (0xa3a3, 0xff03),
    (0xa3a4, 0xff04),
    (0xa3a5, 0xff05),
    (0xa3a6, 0xff06),
    (0xa3a7, 0xff07),
    (0xa3a8, 0xff08),
    (0xa3a9, 0xff09),
    (0xa3aa, 0xff0a),
    (0xa3ab, 0xff0b),
    (0xa3ac, 0xff0c),
    (0xa3ad, 0xff0d),
    (0xa3ae, 0xff0e),
    (0xa3af, 0xff0f),
    (0xa3b0, 0xff10),
    (0xa3b1, 0xff11),
    (0xa3b2, 0xff12),
    (0xa3b3, 0xff13),
    (0xa3b4, 0xff14),
    (0xa3b5, 0xff15),
    (0xa3b6, 0xff16),
    (0xa3b7, 0xff17),
    (0xa3b8, 0xff18),
    (0xa3b9, 0xff19),
    (0xa3ba, 0xff1a),
    (0xa3bb, 0xff1b),
    (0xa3bc, 0xff1c),
    (0xa3bd, 0xff1d),
    (0xa3be, 0xff1e),
    (0xa3bf, 0xff1f),
    (0xa3c0, 0xff20),
    (0xa3c1, 0xff21),
    (0xa3c2, 0xff22),
    (0xa3c3, 0xff23),
    (0xa3c4, 0xff24),
    (0xa3c5, 0xff25),
    (0xa3c6, 0xff26),
    (0xa3c7, 0xff27),
    (0xa3c8, 0xff28),
    (0xa3c9, 0xff29),
    (0xa3ca, 0xff2a),
    (0xa3cb, 0xff2b),
    (0xa3cc, 0xff2c),
    (0xa3cd, 0xff2d),
    (0xa3ce, 0xff2e),
    (0xa3cf, 0xff2f),
    (0xa3d0, 0xff30),
    (0xa3d1, 0xff31),
    (0xa3d2, 0xff32),
    (0xa3d3, 0xff33),
    (0xa3d4, 0xff34),
    (0xa3d5, 0xff35),
    (0xa3d6, 0xff36),
    (0xa3d7, 0xff37),
    (0xa3d8, 0xff38),
    (0xa3d9, 0xff39),
    (0xa3da, 0xff3a),
    (0xa3db, 0xff3b),
    (0xa3dc, 0xffe6),
    (0xa3dd, 0xff3d),
    (0xa3de, 0xff3e),
    (0xa3df, 0xff3f),
    (0xa3e0, 0xff40),
    (0xa3e1, 0xff41),
    (0xa3e2, 0xff42),
    (0xa3e3, 0xff43),
    (0xa3e4, 0xff44),
    (0xa3e5, 0xff45),
    (0xa3e6, 0xff46),
    (0xa3e7, 0xff47),
    (0xa3e8, 0xff48),
    (0xa3e9, 0xff49),
    (0xa3ea, 0xff4a),
    (0xa3eb, 0xff4b),
    (0xa3ec, 0xff4c),
    (0xa3ed, 0xff4d),
    (0xa3ee, 0xff4e),
    (0xa3ef, 0xff4f),
    (0xa3f0, 0xff50),
    (0xa3f1, 0xff51),
    (0xa3f2, 0xff52),
    (0xa3f3, 0xff53),
    (0xa3f4, 0xff54),
    (0xa3f5, 0xff55),
    (0xa3f6, 0xff56),
    (0xa3f7, 0xff57),
    (0xa3f8, 0xff58),
    (0xa3f9, 0xff59),
    (0xa3fa, 0xff5a),
    (0xa3fb, 0xff5b),
    (0xa3fc, 0xff5c),
    (0xa3fd, 0xff5d),
    (0xa3fe, 0xffe3),
    (0xa4a1, 0x3131),
    (0xa4a2, 0x3132),
    (0xa4a3, 0x3133),
    (0xa4a4, 0x3134),
    (0xa4a5, 0x3135),
    (0xa4a6, 0x3136),
    (0xa4a7, 0x3137),
    (0xa4a8, 0x3138),
    (0xa4a9, 0x3139),
    (0xa4aa, 0x313a),
    (0xa4ab, 0x313b),
    (0xa4ac, 0x313c),
    (0xa4ad, 0x313d),
    (0xa4ae, 0x313e),
    (0xa4af, 0x313f),
    (0xa4b0, 0x3140),
    (0xa4b1, 0x3141),
    (0xa4b2, 0x3142),
    (0xa4b3, 0x3143),
    (0xa4b4, 0x3144),
    (0xa4b5, 0x3145),
    (0xa4b6, 0x3146),
    (0xa4b7, 0x3147),
    (0xa4b8, 0x3148),
    (0xa4b9, 0x3149),
    (0xa4ba, 0x314a),
    (0xa4bb, 0x314b),
    (0xa4bc, 0x314c),
    (0xa4bd, 0x314d),
    (0xa4be, 0x314e),
    (0xa4bf, 0x314f),
    (0xa4c0, 0x3150),
    (0xa4c1, 0x3151),
    (0xa4c2, 0x3152),
    (0xa4c3, 0x3153),
    (0xa4c4, 0x3154),
    (0xa4c5, 0x3155),
    (0xa4c6, 0x3156),
    (0xa4c7, 0x3157),
    (0xa4c8, 0x3158),
    (0xa4c9, 0x3159),
    (0xa4ca, 0x315a),
    (0xa4cb, 0x315b),
    (0xa4cc, 0x315c),
    (0xa4cd, 0x315d),
    (0xa4ce, 0x315e),
    (0xa4cf, 0x315f),
    (0xa4d0, 0x3160),
    (0xa4d1, 0x3161),
    (0xa4d2, 0x3162),
    (0xa4d3, 0x3163),
    (0xa4d4, 0x3164),
    (0xa4d5, 0x3165),
    (0xa4d6, 0x3166),
    (0xa4d7, 0x3167),
    (0xa4d8, 0x3168),
    (0xa4d9, 0x3169),
    (0xa4da, 0x316a),
    (0xa4db, 0x316b),
    (0xa4dc, 0x316c),
    (0xa4dd, 0x316d),
    (0xa4de, 0x316e),
    (0xa4df, 0x316f),
    (0xa4e0, 0x3170),
    (0xa4e1, 0x3171),
    (0xa4e2, 0x3172),
    (0xa4e3, 0x3173),
    (0xa4e4, 0x3174),
    (0xa4e5, 0x3175),
    (0xa4e6, 0x3176),
    (0xa4e7, 0x3177),
    (0xa4e8, 0x3178),
    (0xa4e9, 0x3179),
    (0xa4ea, 0x317a),
    (0xa4eb, 0x317b),
    (0xa4ec, 0x317c),
    (0xa4ed, 0x317d),
    (0xa4ee, 0x317e),
    (0xa4ef, 0x317f),
    (0xa4f0, 0x3180),
    (0xa4f1, 0x3181),
    (0xa4f2, 0x3182),
    (0xa4f3, 0x3183),
    (0xa4f4, 0x3184),
    (0xa4f5, 0x3185),
    (0xa4f6, 0x3186),
    (0xa4f7, 0x3187),
    (0xa4f8, 0x3188),
    (0xa4f9, 0x3189),
    (0xa4fa, 0x318a),
    (0xa4fb, 0x318b),
    (0xa4fc, 0x318c),
    (0xa4fd, 0x318d),
    (0xa4fe, 0x318e),
    (0xa5a1, 0x2170),
    (0xa5a2, 0x2171),
    (0xa5a3, 0x2172),
    (0xa5a4, 0x2173),
    (0xa5a5, 0x2174),
    (0xa5a6, 0x2175),
    (0xa5a7, 0x2176),
    (0xa5a8, 0x2177),
    (0xa5a9, 0x2178),
    (0xa5aa, 0x2179),
    (0xa5b0, 0x2160),
    (0xa5b1, 0x2161),
    (0xa5b2, 0x2162),
    (0xa5b3, 0x2163),
    (0xa5b4, 0x2164),
    (0xa5b5, 0x2165),
    (0xa5b6, 0x2166),
    (0xa5b7, 0x2167),
    (0xa5b8, 0x2168),
    (0xa5b9, 0x2169),
    (0xa5c1, 0x0391),
    (0xa5c2, 0x0392),
    (0xa5c3, 0x0393),
    (0xa5c4, 0x0394),
    (0xa5c5, 0x0395),
    (0xa5c6, 0x0396),
    (0xa5c7, 0x0397),
    (0xa5c8, 0x0398),
    (0xa5c9, 0x0399),
    (0xa5ca, 0x039a),
    (0xa5cb, 0x039b),
    (0xa5cc, 0x039c),
    (0xa5cd, 0x039d),
    (0xa5ce, 0x039e),
    (0xa5cf, 0x039f),
    (0xa5d0, 0x03a0),
    (0xa5d1, 0x03a1),
    (0xa5d2, 0x03a3),
    (0xa5d3, 0x03a4),
    (0xa5d4, 0x03a5),
    (0xa5d5, 0x03a6),
    (0xa5d6, 0x03a7),
    (0xa5d7, 0x03a8),
    (0xa5d8, 0x03a9),
    (0xa5e1, 0x03b1),
    (0xa5e2, 0x03b2),
    (0xa5e3, 0x03b3),
    (0xa5e4, 0x03b4),
    (0xa5e5, 0x03b5),
    (0xa5e6, 0x03b6),
    (0xa5e7, 0x03b7),
    (0xa5e8, 0x03b8),
    (0xa5e9, 0x03b9),
    (0xa5ea, 0x03ba),
    (0xa5eb, 0x03bb),
    (0xa5ec, 0x03bc),
    (0xa5ed, 0x03bd),
    (0xa5ee, 0x03be),
    (0xa5ef, 0x03bf),
    (0xa5f0, 0x03c0),
    (0xa5f1, 0x03c1),
    (0xa5f2, 0x03c3),
    (0xa5f3, 0x03c4),
    (0xa5f4, 0x03c5),
    (0xa5f5, 0x03c6),
    (0xa5f6, 0x03c7),
    (0xa5f7, 0x03c8),
    (0xa5f8, 0x03c9),
    (0xa6a1, 0x2500),
    (0xa6a2, 0x2502),
    (0xa6a3, 0x250c),
    (0xa6a4, 0x2510),
    (0xa6a5, 0x2518),
    (0xa6a6, 0x2514),
    (0xa6a7, 0x251c),
    (0xa6a8, 0x252c),
    (0xa6a9, 0x2524),
    (0xa6aa, 0x2534),
    (0xa6ab, 0x253c),
    (0xa6ac, 0x2501),
    (0xa6ad, 0x2503),
    (0xa6ae, 0x250f),
    (0xa6af, 0x2513),
    (0xa6b0, 0x251b),
    (0xa6b1, 0x2517),
    (0xa6b2, 0x2523),
    (0xa6b3, 0x2533),
    (0xa6b4, 0x252b),
    (0xa6b5, 0x253b),
    (0xa6b6, 0x254b),
    (0xa6b7, 0x2520),
    (0xa6b8, 0x252f),
    (0xa6b9, 0x2528),
    (0xa6ba, 0x2537),
    (0xa6bb, 0x253f),
    (0xa6bc, 0x251d),
    (0xa6bd, 0x2530),
    (0xa6be, 0x2525),
    (0xa6bf, 0x2538),
    (0xa6c0, 0x2542),
    (0xa6c1, 0x2512),
    (0xa6c2, 0x2511),
    (0xa6c3, 0x251a),
    (0xa6c4, 0x2519),
    (0xa6c5, 0x2516),
    (0xa6c6, 0x2515),
    (0xa6c7, 0x250e),
    (0xa6c8, 0x250d),
    (0xa6c9, 0x251e),
    (0xa6ca, 0x251f),
    (0xa6cb, 0x2521),
    (0xa6cc, 0x2522),
    (0xa6cd, 0x2526),
    (0xa6ce, 0x2527),
    (0xa6cf, 0x2529),
    (0xa6d0, 0x252a),
    (0xa6d1, 0x252d),
    (0xa6d2, 0x252e),
    (0xa6d3, 0x2531),
    (0xa6d4, 0x2532),
    (0xa6d5, 0x2535),
    (0xa6d6, 0x2536),
    (0xa6d7, 0x2539),
    (0xa6d8, 0x253a),
    (0xa6d9, 0x253d),
    (0xa6da, 0x253e),
    (0xa6db, 0x2540),
    (0xa6dc, 0x2541),
    (0xa6dd, 0x2543),
    (0xa6de, 0x2544),
    (0xa6df, 0x2545),
    (0xa6e0, 0x2546),
    (0xa6e1, 0x2547),
    (0xa6e2, 0x2548),
    (0xa6e3, 0x2549),
    (0xa6e4, 0x254a),
    (0xa7a1, 0x3395),
    (0xa7a2, 0x3396),
    (0xa7a3, 0x3397),
    (0xa7a4, 0x2113),
    (0xa7a5, 0x3398),
    (0xa7a6, 0x33c4),
    (0xa7a7, 0x33a3),
    (0xa7a8, 0x33a4),
    (0xa7a9, 0x33a5),
    (0xa7aa, 0x33a6),
    (0xa7ab, 0x3399),
    (0xa7ac, 0x339a),
    (0xa7ad, 0x339b),
    (0xa7ae, 0x339c),
    (0xa7af, 0x339d),
    (0xa7b0, 0x339e),
    (0xa7b1, 0x339f),
    (0xa7b2, 0x33a0),
    (0xa7b3, 0x33a1),
    (0xa7b4, 0x33a2),
    (0xa7b5, 0x33ca),
    (0xa7b6, 0x338d),
    (0xa7b7, 0x338e),
    (0xa7b8, 0x338f),
    (0xa7b9, 0x33cf),
    (0xa7ba, 0x3388),
    (0xa7bb, 0x3389),
    (0xa7bc, 0x33c8),
    (0xa7bd, 0x33a7),
    (0xa7be, 0x33a8),
    (0xa7bf, 0x33b0),
    (0xa7c0, 0x33b1),
    (0xa7c1, 0x33b2),
    (0xa7c2, 0x33b3),
    (0xa7c3, 0x33b4),
    (0xa7c4, 0x33b5),
    (0xa7c5, 0x33b6),
    (0xa7c6, 0x33b7),
    (0xa7c7, 0x33b8),
    (0xa7c8, 0x33b9),
    (0xa7c9, 0x3380),
    (0xa7ca, 0x3381),
    (0xa7cb, 0x3382),
    (0xa7cc, 0x3383),
    (0xa7cd, 0x3384),
    (0xa7ce, 0x33ba),
    (0xa7cf, 0x33bb),
    (0xa7d0, 0x33bc),
    (0xa7d1, 0x33bd),
    (0xa7d2, 0x33be),
    (0xa7d3, 0x33bf),
    (0xa7d4, 0x3390),
    (0xa7d5, 0x3391),
    (0xa7d6, 0x3392),
    (0xa7d7, 0x3393),
    (0xa7d8, 0x3394),
    (0xa7d9, 0x2126),
    (0xa7da, 0x33c0),
    (0xa7db, 0x33c1),
    (0xa7dc, 0x338a),
    (0xa7dd, 0x338b),
    (0xa7de, 0x338c),
    (0xa7df, 0x33d6),
    (0xa7e0, 0x33c5),
    (0xa7e1, 0x33ad),
    (0xa7e2, 0x33ae),
    (0xa7e3, 0x33af),
    (0xa7e4, 0x33db),
    (0xa7e5, 0x33a9),
    (0xa7e6, 0x33aa),
    (0xa7e7, 0x33ab),
    (0xa7e8, 0x33ac),
    (0xa7e9, 0x33dd),
    (0xa7ea, 0x33d0),
    (0xa7eb, 0x33d3),
    (0xa7ec, 0x33c3),
    (0xa7ed, 0x33c9),
    (0xa7ee, 0x33dc),
    (0xa7ef, 0x33c6),
    (0xa8a1, 0x00c6),
    (0xa8a2, 0x00d0),
    (0xa8a3, 0x00aa),
    (0xa8a4, 0x0126),
    (0xa8a6, 0x0132),
    (0xa8a8, 0x013f),
    (0xa8a9, 0x0141),
    (0xa8aa, 0x00d8),
    (0xa8ab, 0x0152),
    (0xa8ac, 0x00ba),
    (0xa8ad, 0x00de),
    (0xa8ae, 0x0166),
    (0xa8af, 0x014a),
    (0xa8b1, 0x3260),
    (0xa8b2, 0x3261),
    (0xa8b3, 0x3262),
    (0xa8b4, 0x3263),
    (0xa8b5, 0x3264),
    (0xa8b6, 0x3265),
    (0xa8b7, 0x3266),
    (0xa8b8, 0x3267),
    (0xa8b9, 0x3268),
    (0xa8ba, 0x3269),
    (0xa8bb, 0x326a),
    (0xa8bc, 0x326b),
    (0xa8bd, 0x326c),
    (0xa8be, 0x326d),
    (0xa8bf, 0x326e),
    (0xa8c0, 0x326f),
    (0xa8c1, 0x3270),
    (0xa8c2, 0x3271),
    (0xa8c3, 0x3272),
    (0xa8c4, 0x3273),
    (0xa8c5, 0x3274),
    (0xa8c6, 0x3275),
    (0xa8c7, 0x3276),
    (0xa8c8, 0x3277),
    (0xa8c9, 0x3278),
    (0xa8ca, 0x3279),
    (0xa8cb, 0x327a),
    (0xa8cc, 0x327b),
    (0xa8cd, 0x24d0),
    (0xa8ce, 0x24d1),
    (0xa8cf, 0x24d2),
    (0xa8d0, 0x24d3),
    (0xa8d1, 0x24d4),
    (0xa8d2, 0x24d5),
    (0xa8d3, 0x24d6),
    (0xa8d4, 0x24d7),
    (0xa8d5, 0x24d8),
    (0xa8d6, 0x24d9),
    (0xa8d7, 0x24da),
    (0xa8d8, 0x24db),
    (0xa8d9, 0x24dc),
    (0xa8da, 0x24dd),
    (0xa8db, 0x24de),
    (0xa8dc, 0x24df),
    (0xa8dd, 0x24e0),
    (0xa8de, 0x24e1),
    (0xa8df, 0x24e2),
    (0xa8e0, 0x24e3),
    (0xa8e1, 0x24e4),
    (0xa8e2, 0x24e5),
    (0xa8e3, 0x24e6),
    (0xa8e4, 0x24e7),
    (0xa8e5, 0x24e8),
    (0xa8e6, 0x24e9),
    (0xa8e7, 0x2460),
    (0xa8e8, 0x2461),
    (0xa8e9, 0x2462),
    (0xa8ea, 0x2463),
    (0xa8eb, 0x2464),
    (0xa8ec, 0x2465),
    (0xa8ed, 0x2466),
    (0xa8ee, 0x2467),
    (0xa8ef, 0x2468),
    (0xa8f0, 0x2469),
    (0xa8f1, 0x246a),
    (0xa8f2, 0x246b),
    (0xa8f3, 0x246c),
    (0xa8f4, 0x246d),
    (0xa8f5, 0x246e),
    (0xa8f6, 0x00bd),
    (0xa8f7, 0x2153),
    (0xa8f8, 0x2154),
    (0xa8f9, 0x00bc),
    (0xa8fa, 0x00be),
    (0xa8fb, 0x215b),
    (0xa8fc, 0x215c),
    (0xa8fd, 0x215d),
    (0xa8fe, 0x215e),
    (0xa9a1, 0x00e6),
    (0xa9a2, 0x0111),
    (0xa9a3, 0x00f0),
    (0xa9a4, 0x0127),
    (0xa9a5, 0x0131),
    (0xa9a6, 0x0133),
    (0xa9a7, 0x0138),
    (0xa9a8, 0x0140),
    (0xa9a9, 0x0142),
    (0xa9aa, 0x00f8),
    (0xa9ab, 0x0153),
    (0xa9ac, 0x00df),
    (0xa9ad, 0x00fe),
    (0xa9ae, 0x0167),
    (0xa9af, 0x014b),
    (0xa9b0, 0x0149),
    (0xa9b1, 0x3200),
    (0xa9b2, 0x3201),
    (0xa9b3, 0x3202),
    (0xa9b4, 0x3203),
    (0xa9b5, 0x3204),
    (0xa9b6, 0x3205),
    (0xa9b7, 0x3206),
    (0xa9b8, 0x3207),
    (0xa9b9, 0x3208),
    (0xa9ba, 0x3209),
    (0xa9bb, 0x320a),
    (0xa9bc, 0x320b),
    (0xa9bd, 0x320c),
    (0xa9be, 0x320d),
    (0xa9bf, 0x320e),
    (0xa9c0, 0x320f),
    (0xa9c1, 0x3210),
    (0xa9c2, 0x3211),
    (0xa9c3, 0x3212),
    (0xa9c4, 0x3213),
    (0xa9c5, 0x3214),
    (0xa9c6, 0x3215),
    (0xa9c7, 0x3216),
    (0xa9c8, 0x3217),
    (0xa9c9, 0x3218),
    (0xa9ca, 0x3219),
    (0xa9cb, 0x321a),
    (0xa9cc, 0x321b),
    (0xa9cd, 0x249c),
    (0xa9ce, 0x249d),
    (0xa9cf, 0x249e),
    (0xa9d0, 0x249f),
    (0xa9d1, 0x24a0),
    (0xa9d2, 0x24a1),
    (0xa9d3, 0x24a2),
    (0xa9d4, 0x24a3),
    (0xa9d5, 0x24a4),
    (0xa9d6, 0x24a5),
    (0xa9d7, 0x24a6),
    (0xa9d8, 0x24a7),
    (0xa9d9, 0x24a8),
    (0xa9da, 0x24a9),
    (0xa9db, 0x24aa),
    (0xa9dc, 0x24ab),
    (0xa9dd, 0x24ac),
    (0xa9de, 0x24ad),
    (0xa9df, 0x24ae),
    (0xa9e0, 0x24af),
    (0xa9e1, 0x24b0),
    (0xa9e2, 0x24b1),
    (0xa9e3, 0x24b2),
    (0xa9e4, 0x24b3),
    (0xa9e5, 0x24b4),
    (0xa9e6, 0x24b5),
    (0xa9e7, 0x2474),
    (0xa9e8, 0x2475),
    (0xa9e9, 0x2476),
    (0xa9ea, 0x2477),
    (0xa9eb, 0x2478),
    (0xa9ec, 0x2479),
    (0xa9ed, 0x247a),
    (0xa9ee, 0x247b),
    (0xa9ef, 0x247c),
    (0xa9f0, 0x247d),
    (0xa9f1, 0x247e),
    (0xa9f2, 0x247f),
    (0xa9f3, 0x2480),
    (0xa9f4, 0x2481),
    (0xa9f5, 0x2482),
    (0xa9f6, 0x00b9),
    (0xa9f7, 0x00b2),
    (0xa9f8, 0x00b3),
    (0xa9f9, 0x2074),
    (0xa9fa, 0x207f),
    (0xa9fb, 0x2081),
    (0xa9fc, 0x2082),
    (0xa9fd, 0x2083),
    (0xa9fe, 0x2084),
    (0xaaa1, 0x3041),
    (0xaaa2, 0x3042),
    (0xaaa3, 0x3043),
    (0xaaa4, 0x3044),
    (0xaaa5, 0x3045),
    (0xaaa6, 0x3046),
    (0xaaa7, 0x3047),
    (0xaaa8, 0x3048),
    (0xaaa9, 0x3049),
    (0xaaaa, 0x304a),
    (0xaaab, 0x304b),
    (0xaaac, 0x304c),
    (0xaaad, 0x304d),
    (0xaaae, 0x304e),
    (0xaaaf, 0x304f),
    (0xaab0, 0x3050),
    (0xaab1, 0x3051),
    (0xaab2, 0x3052),
    (0xaab3, 0x3053),
    (0xaab4, 0x3054),
    (0xaab5, 0x3055),
    (0xaab6, 0x3056),
    (0xaab7, 0x3057),
    (0xaab8, 0x3058),
    (0xaab9, 0x3059),
    (0xaaba, 0x305a),
    (0xaabb, 0x305b),
    (0xaabc, 0x305c),
    (0xaabd, 0x305d),
    (0xaabe, 0x305e),
    (0xaabf, 0x305f),
    (0xaac0, 0x3060),
    (0xaac1, 0x3061),
    (0xaac2, 0x3062),
    (0xaac3, 0x3063),
    (0xaac4, 0x3064),
    (0xaac5, 0x3065),
    (0xaac6, 0x3066),
    (0xaac7, 0x3067),
    (0xaac8, 0x3068),
    (0xaac9, 0x3069),
    (0xaaca, 0x306a),
    (0xaacb, 0x306b),
    (0xaacc, 0x306c),
    (0xaacd, 0x306d),
    (0xaace, 0x306e),
    (0xaacf, 0x306f),
    (0xaad0, 0x3070),
    (0xaad1, 0x3071),
    (0xaad2, 0x3072),
    (0xaad3, 0x3073),
    (0xaad4, 0x3074),
    (0xaad5, 0x3075),
    (0xaad6, 0x3076),
    (0xaad7, 0x3077),
    (0xaad8, 0x3078),
    (0xaad9, 0x3079),
    (0xaada, 0x307a),
    (0xaadb, 0x307b),
    (0xaadc, 0x307c),
    (0xaadd, 0x307d),
    (0xaade, 0x307e),
    (0xaadf, 0x307f),
    (0xaae0, 0x3080),
    (0xaae1, 0x3081),
    (0xaae2, 0x3082),
    (0xaae3, 0x3083),
    (0xaae4, 0x3084),
    (0xaae5, 0x3085),
    (0xaae6, 0x3086),
    (0xaae7, 0x3087),
    (0xaae8, 0x3088),
    (0xaae9, 0x3089),
    (0xaaea, 0x308a),
    (0xaaeb, 0x308b),
    (0xaaec, 0x308c),
    (0xaaed, 0x308d),
    (0xaaee, 0x308e),
    (0xaaef, 0x308f),
    (0xaaf0, 0x3090),
    (0xaaf1, 0x3091),
    (0xaaf2, 0x3092),
    (0xaaf3, 0x3093),
    (0xaba1, 0x30a1),
    (0xaba2, 0x30a2),
    (0xaba3, 0x30a3),
    (0xaba4, 0x30a4),
    (0xaba5, 0x30a5),
    (0xaba6, 0x30a6),
    (0xaba7, 0x30a7),
    (0xaba8, 0x30a8),
    (0xaba9, 0x30a9),
    (0xabaa, 0x30aa),
    (0xabab, 0x30ab),
    (0xabac, 0x30ac),
    (0xabad, 0x30ad),
    (0xabae, 0x30ae),
    (0xabaf, 0x30af),
    (0xabb0, 0x30b0),
    (0xabb1, 0x30b1),
    (0xabb2, 0x30b2),
    (0xabb3, 0x30b3),
    (0xabb4, 0x30b4),
    (0xabb5, 0x30b5),
    (0xabb6, 0x30b6),
    (0xabb7, 0x30b7),
    (0xabb8, 0x30b8),
    (0xabb9, 0x30b9),
    (0xabba, 0x30ba),
    (0xabbb, 0x30bb),
    (0xabbc, 0x30bc),
    (0xabbd, 0x30bd),
    (0xabbe, 0x30be),
    (0xabbf, 0x30bf),
    (0xabc0, 0x30c0),
    (0xabc1, 0x30c1),
    (0xabc2, 0x30c2),
    (0xabc3, 0x30c3),
    (0xabc4, 0x30c4),
    (0xabc5, 0x30c5),
    (0xabc6, 0x30c6),
    (0xabc7, 0x30c7),
    (0xabc8, 0x30c8),
    (0xabc9, 0x30c9),
    (0xabca, 0x30ca),
    (0xabcb, 0x30cb),
    (0xabcc, 0x30cc),
    (0xabcd, 0x30cd),
    (0xabce, 0x30ce),
    (0xabcf, 0x30cf),
    (0xabd0, 0x30d0),
    (0xabd1, 0x30d1),
    (0xabd2, 0x30d2),
    (0xabd3, 0x30d3),
    (0xabd4, 0x30d4),
    (0xabd5, 0x30d5),
    (0xabd6, 0x30d6),
    (0xabd7, 0x30d7),
    (0xabd8, 0x30d8),
    (0xabd9, 0x30d9),
    (0xabda, 0x30da),
    (0xabdb, 0x30db),
    (0xabdc, 0x30dc),
    (0xabdd, 0x30dd),
    (0xabde, 0x30de),
    (0xabdf, 0x30df),
    (0xabe0, 0x30e0),
    (0xabe1, 0x30e1),
    (0xabe2, 0x30e2),
    (0xabe3, 0x30e3),
    (0xabe4, 0x30e4),
    (0xabe5, 0x30e5),
    (0xabe6, 0x30e6),
    (0xabe7, 0x30e7),
    (0xabe8, 0x30e8),
    (0xabe9, 0x30e9),
    (0xabea, 0x30ea),
    (0xabeb, 0x30eb),
    (0xabec, 0x30ec),
    (0xabed, 0x30ed),
    (0xabee, 0x30ee),
    (0xabef, 0x30ef),
    (0xabf0, 0x30f0),
    (0xabf1, 0x30f1),
    (0xabf2, 0x30f2),
    (0xabf3, 0x30f3),
    (0xabf4, 0x30f4),
    (0xabf5, 0x30f5),
    (0xabf6, 0x30f6),
    (0xaca1, 0x0410),
    (0xaca2, 0x0411),
    (0xaca3, 0x0412),
    (0xaca4, 0x0413),
    (0xaca5, 0x0414),
    (0xaca6, 0x0415),
    (0xaca7, 0x0401),
    (0xaca8, 0x0416),
    (0xaca9, 0x0417),
    (0xacaa, 0x0418),
    (0xacab, 0x0419),
    (0xacac, 0x041a),
    (0xacad, 0x041b),
    (0xacae, 0x041c),
    (0xacaf, 0x041d),
    (0xacb0, 0x041e),
    (0xacb1, 0x041f),
    (0xacb2, 0x0420),
    (0xacb3, 0x0421),
    (0xacb4, 0x0422),
    (0xacb5, 0x0423),
    (0xacb6, 0x0424),
    (0xacb7, 0x0425),
    (0xacb8, 0x0426),
    (0xacb9, 0x0427),
    (0xacba, 0x0428),
    (0xacbb, 0x0429),
    (0xacbc, 0x042a),
    (0xacbd, 0x042b),
    (0xacbe, 0x042c),
    (0xacbf, 0x042d),
    (0xacc0, 0x042e),
    (0xacc1, 0x042f),
    (0xacd1, 0x0430),
    (0xacd2, 0x0431),
    (0xacd3, 0x0432),
    (0xacd4, 0x0433),
    (0xacd5, 0x0434),
    (0xacd6, 0x0435),
    (0xacd7, 0x0451),
    (0xacd8, 0x0436),
    (0xacd9, 0x0437),
    (0xacda, 0x0438),
    (0xacdb, 0x0439),
    (0xacdc, 0x043a),
    (0xacdd, 0x043b),
    (0xacde, 0x043c),
    (0xacdf, 0x043d),
    (0xace0, 0x043e),
    (0xace1, 0x043f),
    (0xace2, 0x0440),
    (0xace3, 0x0441),
    (0xace4, 0x0442),
    (0xace5, 0x0443),
    (0xace6, 0x0444),
    (0xace7, 0x0445),
    (0xace8, 0x0446),
    (0xace9, 0x0447),
    (0xacea, 0x0448),
    (0xaceb, 0x0449),
    (0xacec, 0x044a),
    (0xaced, 0x044b),
    (0xacee, 0x044c),
    (0xacef, 0x044d),
    (0xacf0, 0x044e),
    (0xacf1, 0x044f),
];

/// Encode a Unicode character into a 2-byte CP949 `(lead, trail)` pair if representable.
pub(crate) fn cp949_encode_char(ch: char) -> Option<(u8, u8)> {
    let cp = ch as u32;
    if (0xAC00..=0xD7A3).contains(&cp) {
        let idx = (cp - 0xAC00) as usize;
        let word = idx / 64;
        let bit = idx % 64;
        let is_ks = ((KS_HANGUL_BITS[word] >> bit) & 1) != 0;
        let mut r1 = 0usize;
        for &w in &KS_HANGUL_BITS[..word] {
            r1 += w.count_ones() as usize;
        }
        let mask = (1u64 << bit) - 1;
        r1 += (KS_HANGUL_BITS[word] & mask).count_ones() as usize;

        if is_ks {
            let b1 = (0xB0 + r1 / 94) as u8;
            let b2 = (0xA1 + r1 % 94) as u8;
            return Some((b1, b2));
        }
        let uhc_rank = idx - r1;
        let (b1, rem) = if uhc_rank < 32 * 178 {
            ((0x81 + uhc_rank / 178) as u8, uhc_rank % 178)
        } else {
            let r2 = uhc_rank - 32 * 178;
            ((0xA1 + r2 / 84) as u8, r2 % 84)
        };
        let b2 = if rem < 26 {
            (0x41 + rem) as u8
        } else if rem < 52 {
            (0x61 + (rem - 26)) as u8
        } else {
            (0x81 + (rem - 52)) as u8
        };
        return Some((b1, b2));
    }
    if cp <= 0xFFFF {
        let u = cp as u16;
        if let Some(&(k, _)) = KS_SYMBOLS.iter().find(|&&(_, v)| v == u) {
            return Some(((k >> 8) as u8, (k & 0xFF) as u8));
        }
    }
    None
}

/// Decode a 2-byte CP949 `(lead, trail)` pair into its Unicode character.
pub(crate) fn cp949_decode_pair(b1: u8, b2: u8) -> Option<char> {
    // 1. KS X 1001 Hangul syllables: 0xB0..=0xC8, 0xA1..=0xFE
    if (0xB0..=0xC8).contains(&b1) && (0xA1..=0xFE).contains(&b2) {
        let target_rank = usize::from(b1 - 0xB0) * 94 + usize::from(b2 - 0xA1);
        let mut seen = 0usize;
        for (wi, &w) in KS_HANGUL_BITS.iter().enumerate() {
            let ones = w.count_ones() as usize;
            if seen + ones > target_rank {
                let mut rem = target_rank - seen;
                for bi in 0..64 {
                    if ((w >> bi) & 1) != 0 {
                        if rem == 0 {
                            let idx = wi * 64 + bi;
                            if idx < 11_172 {
                                return char::from_u32(0xAC00 + idx as u32);
                            }
                            return None;
                        }
                        rem -= 1;
                    }
                }
            }
            seen += ones;
        }
        return None;
    }

    // 2. KS X 1001 symbols/Jamo/punctuation: 0xA1..=0xAC, 0xA1..=0xFE
    if (0xA1..=0xAC).contains(&b1) && (0xA1..=0xFE).contains(&b2) {
        let key = (u16::from(b1) << 8) | u16::from(b2);
        if let Ok(pos) = KS_SYMBOLS.binary_search_by_key(&key, |&(k, _)| k) {
            return char::from_u32(u32::from(KS_SYMBOLS[pos].1));
        }
    }

    // 3. UHC extended Hangul syllables: 0x81..=0xC6 with valid trail bytes
    if (0x81..=0xC6).contains(&b1) {
        let trail_off = if (0x41..=0x5A).contains(&b2) {
            Some(usize::from(b2 - 0x41))
        } else if (0x61..=0x7A).contains(&b2) {
            Some(26 + usize::from(b2 - 0x61))
        } else if (b1 <= 0xA0 && (0x81..=0xFE).contains(&b2))
            || (b1 > 0xA0 && (0x81..=0xA0).contains(&b2))
        {
            Some(52 + usize::from(b2 - 0x81))
        } else {
            None
        }?;

        let target_uhc_rank = if b1 <= 0xA0 {
            usize::from(b1 - 0x81) * 178 + trail_off
        } else {
            32 * 178 + usize::from(b1 - 0xA1) * 84 + trail_off
        };
        if target_uhc_rank >= 8_822 {
            return None;
        }

        let mut seen_zeros = 0usize;
        for (wi, &w) in KS_HANGUL_BITS.iter().enumerate() {
            let valid_bits = if wi == 174 { 11_172 - 174 * 64 } else { 64 };
            let mask = if valid_bits == 64 {
                u64::MAX
            } else {
                (1u64 << valid_bits) - 1
            };
            let zeros = ((!w) & mask).count_ones() as usize;
            if seen_zeros + zeros > target_uhc_rank {
                let mut rem = target_uhc_rank - seen_zeros;
                for bi in 0..valid_bits {
                    if ((w >> bi) & 1) == 0 {
                        if rem == 0 {
                            let idx = wi * 64 + bi;
                            if idx < 11_172 {
                                return char::from_u32(0xAC00 + idx as u32);
                            }
                            return None;
                        }
                        rem -= 1;
                    }
                }
            }
            seen_zeros += zeros;
        }
    }

    None
}

// ─────────────────────────────────────────────────────────────────────────────
// RTF 1.9 Group-Stack Parser
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RtfDest {
    Body,
    Ignore,
    FontTbl,
    FontEntry(i32),
    ColorTbl,
    Info,
    InfoTitle,
    InfoAuthor,
    InfoSubject,
    InfoKeywords,
    Header,
    Footer,
    Footnote,
    Field,
    FieldInst,
    FieldResult,
    Pict,
}

#[derive(Debug, Clone)]
struct RtfState {
    dest: RtfDest,
    uc: usize,
    font_idx: i32,
    font_size_half_pt: i32,
    bold: bool,
    italic: bool,
    underline: bool,
    strikeout: bool,
    superscript: bool,
    subscript: bool,
    color_idx: usize,
    bg_color_idx: usize,
    alignment: Alignment,
    margin_left: HwpUnit,
    margin_right: HwpUnit,
    indent: HwpUnit,
    space_before: HwpUnit,
    space_after: HwpUnit,
    in_table: bool,
    outline_level: Option<u8>,
    page_break_before: bool,
}

impl Default for RtfState {
    fn default() -> Self {
        Self {
            dest: RtfDest::Body,
            uc: 1,
            font_idx: 0,
            font_size_half_pt: 20, // 10pt
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            superscript: false,
            subscript: false,
            color_idx: 0,
            bg_color_idx: 0,
            alignment: Alignment::Left,
            margin_left: HwpUnit::ZERO,
            margin_right: HwpUnit::ZERO,
            indent: HwpUnit::ZERO,
            space_before: HwpUnit::ZERO,
            space_after: HwpUnit::ZERO,
            in_table: false,
            outline_level: None,
            page_break_before: false,
        }
    }
}

#[derive(Debug, Clone)]
struct RtfCellDef {
    right_x_twips: i32,
    border_fill: BorderFill,
    v_merge_first: bool,
    v_merge_cont: bool,
    vertical_align: VerticalAlign,
}

impl Default for RtfCellDef {
    fn default() -> Self {
        Self {
            right_x_twips: 2000,
            border_fill: BorderFill::solid_box(1, None),
            v_merge_first: false,
            v_merge_cont: false,
            vertical_align: VerticalAlign::Center,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveBorderSide {
    None,
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Default)]
struct RtfPictAccum {
    ext: String,
    picwgoal: Option<i32>,
    pichgoal: Option<i32>,
    hex: String,
}

#[derive(Debug, Clone)]
struct RtfParsedRow {
    defs: Vec<RtfCellDef>,
    cells: Vec<Vec<Paragraph>>,
}

struct RtfParser {
    doc_info: DocInfo,
    summary: DocumentSummary,
    page_def: PageDef,
    codepage: u32,
    font_map: BTreeMap<i32, String>,
    font_charsets: BTreeMap<i32, i32>,
    colors: Vec<Option<ColorRef>>,
    // Color table accumulators
    ct_r: u8,
    ct_g: u8,
    ct_b: u8,
    ct_has_rgb: bool,
    // Font entry accumulator
    cur_font_buf: String,
    // Body / header / footer / footnote / table buffers
    body_paras: Vec<Paragraph>,
    headers: Vec<HeaderFooter>,
    footers: Vec<HeaderFooter>,
    cur_runs: Vec<Run>,
    cur_para_shape_dirty: bool,
    cur_header_paras: Vec<Paragraph>,
    cur_footer_paras: Vec<Paragraph>,
    cur_footnote_paras: Vec<Paragraph>,
    cur_footnote_runs: Vec<Run>,
    next_footnote_num: u16,
    // Field accumulator
    field_inst: String,
    field_result: String,
    field_cs_id: u16,
    // Pict accumulator
    pict: Option<RtfPictAccum>,
    // Table state
    cur_row_defs: Vec<RtfCellDef>,
    pending_cell_def: RtfCellDef,
    active_border_side: ActiveBorderSide,
    cur_row_cells: Vec<Vec<Paragraph>>,
    cur_cell_paras: Vec<Paragraph>,
    pending_table_rows: Vec<RtfParsedRow>,
    next_table_id: u32,
    // Byte buffer for CP949 / multi-byte hex sequences
    pending_lead_byte: Option<u8>,
    pending_high_surrogate: Option<u16>,
    // Skip counter for `\uN` ANSI fallback chars
    skip_chars: usize,
}

impl RtfParser {
    fn new() -> Self {
        Self {
            doc_info: DocInfo::default(),
            summary: DocumentSummary::default(),
            page_def: PageDef::default(),
            codepage: 949,
            font_map: BTreeMap::new(),
            font_charsets: BTreeMap::new(),
            colors: Vec::new(),
            ct_r: 0,
            ct_g: 0,
            ct_b: 0,
            ct_has_rgb: false,
            cur_font_buf: String::new(),
            body_paras: Vec::new(),
            headers: Vec::new(),
            footers: Vec::new(),
            cur_runs: Vec::new(),
            cur_para_shape_dirty: false,
            cur_header_paras: Vec::new(),
            cur_footer_paras: Vec::new(),
            cur_footnote_paras: Vec::new(),
            cur_footnote_runs: Vec::new(),
            next_footnote_num: 1,
            field_inst: String::new(),
            field_result: String::new(),
            field_cs_id: 0,
            pict: None,
            cur_row_defs: Vec::new(),
            pending_cell_def: RtfCellDef::default(),
            active_border_side: ActiveBorderSide::None,
            cur_row_cells: Vec::new(),
            cur_cell_paras: Vec::new(),
            pending_table_rows: Vec::new(),
            next_table_id: 1,
            pending_lead_byte: None,
            pending_high_surrogate: None,
            skip_chars: 0,
        }
    }

    fn flush_lead_byte(&mut self, state: &RtfState) {
        if let Some(b) = self.pending_lead_byte.take() {
            let ch = char::from(b);
            self.emit_char(ch, state);
        }
    }

    fn current_char_shape(&mut self, state: &RtfState) -> u16 {
        let mut cs = CharShape {
            base_size: HwpUnit::new(state.font_size_half_pt.max(4).saturating_mul(50)),
            bold: state.bold,
            italic: state.italic,
            underline: if state.underline {
                UnderlineKind::Bottom
            } else {
                UnderlineKind::None
            },
            strikeout: state.strikeout,
            superscript: state.superscript,
            subscript: state.subscript,
            ..CharShape::default()
        };
        if let Some(fname) = self.font_map.get(&state.font_idx).cloned() {
            let fid = ensure_font(&mut self.doc_info, &fname);
            cs.font_ids = [fid; 7];
        }
        if let Some(Some(col)) = self.colors.get(state.color_idx) {
            cs.text_color = *col;
        }
        if let Some(Some(bg)) = self.colors.get(state.bg_color_idx) {
            cs.shade_color = Some(*bg);
        }
        ensure_char_shape(&mut self.doc_info, cs)
    }

    fn current_para_shape(&mut self, state: &RtfState) -> u16 {
        let mut ps = ParaShape {
            alignment: state.alignment,
            margin_left: state.margin_left,
            margin_right: state.margin_right,
            indent: state.indent,
            space_before: state.space_before,
            space_after: state.space_after,
            page_break_before: state.page_break_before,
            ..ParaShape::default()
        };
        if let Some(lvl) = state.outline_level {
            ps.heading_kind = HeadingKind::Outline;
            ps.heading_level = lvl.min(5);
        }
        ensure_para_shape(&mut self.doc_info, ps)
    }

    fn push_run_to(target: &mut Vec<Run>, cs_id: u16, ch: char) {
        if let Some(prev) = target.last_mut()
            && prev.control.is_none()
            && prev.char_shape_id == cs_id
        {
            prev.text.push(ch);
            return;
        }
        let mut s = String::new();
        s.push(ch);
        target.push(Run::text(cs_id, s));
    }

    fn emit_char(&mut self, ch: char, state: &RtfState) {
        match state.dest {
            RtfDest::Ignore => {}
            RtfDest::FontEntry(_) | RtfDest::FontTbl => {
                if ch == ';' {
                    if let RtfDest::FontEntry(fid) = state.dest {
                        let name = self.cur_font_buf.trim().to_string();
                        if !name.is_empty() {
                            self.font_map.insert(fid, name);
                        }
                        self.cur_font_buf.clear();
                    }
                } else {
                    self.cur_font_buf.push(ch);
                }
            }
            RtfDest::ColorTbl => {
                if ch == ';' {
                    if self.ct_has_rgb {
                        self.colors
                            .push(Some(ColorRef::rgb(self.ct_r, self.ct_g, self.ct_b)));
                    } else {
                        self.colors.push(None);
                    }
                    self.ct_r = 0;
                    self.ct_g = 0;
                    self.ct_b = 0;
                    self.ct_has_rgb = false;
                }
            }
            RtfDest::Info => {}
            RtfDest::InfoTitle => self.summary.title.push(ch),
            RtfDest::InfoAuthor => self.summary.author.push(ch),
            RtfDest::InfoSubject => self.summary.subject.push(ch),
            RtfDest::InfoKeywords => self.summary.keywords.push(ch),
            RtfDest::Field => {}
            RtfDest::FieldInst => self.field_inst.push(ch),
            RtfDest::FieldResult => {
                if self.field_result.is_empty() {
                    self.field_cs_id = self.current_char_shape(state);
                }
                self.field_result.push(ch);
            }
            RtfDest::Pict => {
                if ch.is_ascii_hexdigit()
                    && let Some(p) = self.pict.as_mut()
                {
                    p.hex.push(ch);
                }
            }
            RtfDest::Footnote => {
                let cs_id = self.current_char_shape(state);
                Self::push_run_to(&mut self.cur_footnote_runs, cs_id, ch);
            }
            RtfDest::Body | RtfDest::Header | RtfDest::Footer => {
                if state.dest == RtfDest::Body
                    && !state.in_table
                    && !self.pending_table_rows.is_empty()
                {
                    self.flush_pending_table();
                }
                let cs_id = self.current_char_shape(state);
                Self::push_run_to(&mut self.cur_runs, cs_id, ch);
                self.cur_para_shape_dirty = true;
            }
        }
    }

    fn emit_control(&mut self, ctrl: InlineControl, state: &RtfState) {
        self.flush_lead_byte(state);
        let cs_id = self.current_char_shape(state);
        match state.dest {
            RtfDest::Body | RtfDest::Header | RtfDest::Footer => {
                self.cur_runs.push(Run::control(cs_id, ctrl));
                self.cur_para_shape_dirty = true;
            }
            RtfDest::Footnote => {
                self.cur_footnote_runs.push(Run::control(cs_id, ctrl));
            }
            _ => {}
        }
    }

    fn emit_hex_byte(&mut self, byte: u8, state: &RtfState) {
        let is_cp949 =
            self.codepage == 949 || self.font_charsets.get(&state.font_idx).copied() == Some(129);
        if is_cp949 {
            if let Some(lead) = self.pending_lead_byte.take() {
                if let Some(ch) = cp949_decode_pair(lead, byte) {
                    self.emit_char(ch, state);
                } else {
                    self.emit_char(char::from(lead), state);
                    if byte >= 0x81 {
                        self.pending_lead_byte = Some(byte);
                    } else {
                        self.emit_char(char::from(byte), state);
                    }
                }
                return;
            }
            if byte >= 0x81 {
                self.pending_lead_byte = Some(byte);
                return;
            }
        }
        self.emit_char(char::from(byte), state);
    }

    fn emit_unicode_code_unit(&mut self, raw: i32, state: &RtfState) {
        self.flush_lead_byte(state);
        let u16_val = if raw < 0 {
            (raw + 65536) as u16
        } else {
            (raw & 0xFFFF) as u16
        };
        if (0xD800..=0xDBFF).contains(&u16_val) {
            self.pending_high_surrogate = Some(u16_val);
            return;
        }
        if (0xDC00..=0xDFFF).contains(&u16_val)
            && let Some(hi) = self.pending_high_surrogate.take()
        {
            let cp = 0x10000 + ((u32::from(hi - 0xD800) << 10) | u32::from(u16_val - 0xDC00));
            if let Some(ch) = char::from_u32(cp) {
                self.emit_char(ch, state);
            }
            return;
        }
        self.pending_high_surrogate = None;
        if let Some(ch) = char::from_u32(u32::from(u16_val)) {
            self.emit_char(ch, state);
        }
    }

    fn flush_paragraph(&mut self, state: &RtfState) {
        self.flush_lead_byte(state);
        let ps_id = self.current_para_shape(state);
        match state.dest {
            RtfDest::Body => {
                let runs = std::mem::take(&mut self.cur_runs);
                let p = Paragraph {
                    para_shape_id: ps_id,
                    page_break: state.page_break_before,
                    runs,
                    ..Paragraph::default()
                };
                if state.in_table {
                    self.cur_cell_paras.push(p);
                } else {
                    if !self.pending_table_rows.is_empty() {
                        self.flush_pending_table();
                    }
                    self.body_paras.push(p);
                }
                self.cur_para_shape_dirty = false;
            }
            RtfDest::Header => {
                let runs = std::mem::take(&mut self.cur_runs);
                self.cur_header_paras.push(Paragraph {
                    para_shape_id: ps_id,
                    runs,
                    ..Paragraph::default()
                });
                self.cur_para_shape_dirty = false;
            }
            RtfDest::Footer => {
                let runs = std::mem::take(&mut self.cur_runs);
                self.cur_footer_paras.push(Paragraph {
                    para_shape_id: ps_id,
                    runs,
                    ..Paragraph::default()
                });
                self.cur_para_shape_dirty = false;
            }
            RtfDest::Footnote => {
                let runs = std::mem::take(&mut self.cur_footnote_runs);
                self.cur_footnote_paras.push(Paragraph {
                    para_shape_id: ps_id,
                    runs,
                    ..Paragraph::default()
                });
            }
            _ => {}
        }
    }

    fn flush_cell(&mut self, state: &RtfState) {
        self.flush_lead_byte(state);
        if !self.cur_runs.is_empty() || self.cur_cell_paras.is_empty() {
            let ps_id = self.current_para_shape(state);
            let runs = std::mem::take(&mut self.cur_runs);
            self.cur_cell_paras.push(Paragraph {
                para_shape_id: ps_id,
                runs,
                ..Paragraph::default()
            });
            self.cur_para_shape_dirty = false;
        }
        self.cur_row_cells
            .push(std::mem::take(&mut self.cur_cell_paras));
    }

    fn flush_row(&mut self) {
        let defs = self.cur_row_defs.clone();
        let cells = std::mem::take(&mut self.cur_row_cells);
        if !cells.is_empty() || !defs.is_empty() {
            self.pending_table_rows.push(RtfParsedRow { defs, cells });
        }
    }

    fn flush_pending_table(&mut self) {
        if self.pending_table_rows.is_empty() {
            return;
        }
        let raw_rows = std::mem::take(&mut self.pending_table_rows);

        // Collect all distinct cell right-edge x positions across rows to compute a unified column grid
        let mut grid_edges: Vec<i32> = Vec::new();
        for row in &raw_rows {
            for def in &row.defs {
                if !grid_edges
                    .iter()
                    .any(|&x| (x - def.right_x_twips).abs() <= 25)
                {
                    grid_edges.push(def.right_x_twips);
                }
            }
        }
        grid_edges.sort_unstable();
        if grid_edges.is_empty() {
            let max_c = raw_rows
                .iter()
                .map(|r| r.cells.len())
                .max()
                .unwrap_or(1)
                .max(1);
            for i in 1..=max_c {
                grid_edges.push((i as i32) * 2000);
            }
        }
        let ncols = grid_edges.len().max(1);

        let find_col_end = |x: i32| -> usize {
            grid_edges
                .iter()
                .enumerate()
                .min_by_key(|&(_, &gx)| (gx - x).abs())
                .map(|(i, _)| i + 1)
                .unwrap_or(1)
        };

        let mut rows: Vec<TableRow> = Vec::with_capacity(raw_rows.len());
        let mut vmerge_anchor: BTreeMap<u16, (usize, usize)> = BTreeMap::new();

        for (r_idx, rrow) in raw_rows.into_iter().enumerate() {
            let mut out_cells: Vec<TableCell> = Vec::new();
            let n = rrow.cells.len().max(rrow.defs.len());
            let mut prev_col = 0usize;
            let mut prev_x = 0i32;

            for i in 0..n {
                let def = rrow.defs.get(i).cloned().unwrap_or_else(|| RtfCellDef {
                    right_x_twips: prev_x + 2000,
                    ..RtfCellDef::default()
                });
                let paras = rrow
                    .cells
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| vec![Paragraph::default()]);
                let end_col = find_col_end(def.right_x_twips).max(prev_col + 1).min(ncols);
                let col = prev_col as u16;
                let col_span = (end_col - prev_col).max(1) as u16;
                let cell_w = twips_to_hwp((def.right_x_twips - prev_x).max(200));
                prev_col = end_col;
                prev_x = def.right_x_twips;

                if def.v_merge_cont
                    && let Some(&(ar, ac)) = vmerge_anchor.get(&col)
                    && let Some(anchor) = rows.get_mut(ar).and_then(|r| r.cells.get_mut(ac))
                {
                    anchor.row_span = anchor.row_span.saturating_add(1);
                    anchor.height = anchor.height + HwpUnit::from_mm(8.0);
                    continue;
                }

                let bf_id = ensure_border_fill(&mut self.doc_info, def.border_fill);
                let cell_idx = out_cells.len();
                if def.v_merge_first {
                    for c in col..col.saturating_add(col_span) {
                        vmerge_anchor.insert(c, (r_idx, cell_idx));
                    }
                } else {
                    for c in col..col.saturating_add(col_span) {
                        vmerge_anchor.remove(&c);
                    }
                }

                out_cells.push(TableCell {
                    col,
                    row: r_idx as u16,
                    col_span,
                    row_span: 1,
                    width: cell_w,
                    height: HwpUnit::from_mm(8.0),
                    border_fill_id: bf_id,
                    margin: Margins {
                        left: HwpUnit::from_mm(1.8),
                        right: HwpUnit::from_mm(1.8),
                        top: HwpUnit::from_mm(1.0),
                        bottom: HwpUnit::from_mm(1.0),
                    },
                    vertical_align: def.vertical_align,
                    is_header: r_idx == 0,
                    formula: None,
                    paragraphs: paras,
                });
            }
            rows.push(TableRow { cells: out_cells });
        }

        let total_w = twips_to_hwp(*grid_edges.last().unwrap_or(&8000)).max(HwpUnit::from_mm(40.0));
        let row_count = rows.len() as u16;
        let tbl_id = self.next_table_id;
        self.next_table_id = self.next_table_id.saturating_add(1);
        let tbl = Table {
            id: tbl_id,
            row_count,
            col_count: ncols as u16,
            width: total_w,
            height: HwpUnit::new(HwpUnit::from_mm(8.0).raw() * i32::from(row_count.max(1))),
            cell_spacing: HwpUnit::ZERO,
            page_break: TablePageBreak::Cell,
            repeat_header: true,
            treat_as_char: true,
            wrap_mode: TextWrapMode::TopAndBottom,
            outer_margin: Margins {
                left: HwpUnit::ZERO,
                right: HwpUnit::ZERO,
                top: HwpUnit::from_mm(1.5),
                bottom: HwpUnit::from_mm(1.5),
            },
            border_fill_id: 1,
            rows,
        };
        self.body_paras.push(Paragraph::with_table(tbl));
    }

    fn apply_cell_border_prop(&mut self, word: &str, param: Option<i32>) {
        let edge = match self.active_border_side {
            ActiveBorderSide::Top => &mut self.pending_cell_def.border_fill.top,
            ActiveBorderSide::Bottom => &mut self.pending_cell_def.border_fill.bottom,
            ActiveBorderSide::Left => &mut self.pending_cell_def.border_fill.left,
            ActiveBorderSide::Right => &mut self.pending_cell_def.border_fill.right,
            ActiveBorderSide::None => return,
        };
        match word {
            "brdrs" | "brdrth" => edge.kind = BorderLineKind::Solid,
            "brdrdb" => edge.kind = BorderLineKind::DoubleSlim,
            "brdrdot" => edge.kind = BorderLineKind::Dot,
            "brdrdash" => edge.kind = BorderLineKind::Dash,
            "brdrnone" => edge.kind = BorderLineKind::None,
            "brdrw" => {
                if let Some(w) = param {
                    edge.width = twips_to_hwp(w.max(1));
                }
            }
            "brdrcf" => {
                if let Some(idx) = param
                    && let Some(Some(col)) = self.colors.get(idx.max(0) as usize)
                {
                    edge.color = *col;
                }
            }
            _ => {}
        }
    }
}

fn decode_hex_bytes(hex: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(hex.len() / 2);
    let mut hi: Option<u8> = None;
    for b in hex.bytes() {
        let nib = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            b'A'..=b'F' => b - b'A' + 10,
            _ => continue,
        };
        if let Some(h) = hi.take() {
            out.push((h << 4) | nib);
        } else {
            hi = Some(nib);
        }
    }
    out
}

fn parse_hyperlink_from_fldinst(inst: &str) -> Option<String> {
    let trimmed = inst.trim();
    let upper = trimmed.to_ascii_uppercase();
    let pos = upper.find("HYPERLINK")?;
    let rest = trimmed[pos + "HYPERLINK".len()..].trim();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"').unwrap_or(stripped.len());
        Some(stripped[..end].to_string())
    } else {
        rest.split_whitespace().next().map(|s| s.to_string())
    }
}

/// Parse an RTF 1.9 (`\ansicpg949` Korean + Unicode) byte stream into an `hwp2x` [`Document`].
/// Maximum RTF input size accepted by [`parse_rtf`] (128 MiB).
const MAX_RTF_BYTES: usize = 128 * 1024 * 1024;
/// Maximum RTF `{ ... }` group nesting depth accepted by [`parse_rtf`].
const MAX_RTF_GROUP_DEPTH: usize = 256;

/// Parse an RTF 1.9 byte buffer (with Korean CP949/EUC-KR and Unicode `\uN` support) into an `hwp2x` [`Document`].
pub fn parse_rtf(bytes: &[u8]) -> Result<Document> {
    if bytes.len() > MAX_RTF_BYTES {
        return Err(Hwp2xError::LimitExceeded(format!(
            "RTF input ({} bytes) exceeds maximum allowed limit ({MAX_RTF_BYTES} bytes)",
            bytes.len()
        )));
    }
    // Skip leading ASCII whitespace
    let mut pos = 0usize;
    while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
        pos += 1;
    }
    if pos + 5 > bytes.len() || &bytes[pos..pos + 5] != b"{\\rtf" {
        return Err(Hwp2xError::InvalidFormat(
            "Input is not a valid RTF document (missing {\\rtf header)".to_string(),
        ));
    }

    let mut p = RtfParser::new();
    let mut stack: Vec<RtfState> = Vec::new();
    let mut state = RtfState::default();
    let mut ignorable_next = false;

    while pos < bytes.len() {
        let b = bytes[pos];
        match b {
            b'{' => {
                if stack.len() >= MAX_RTF_GROUP_DEPTH {
                    return Err(Hwp2xError::LimitExceeded(format!(
                        "RTF group nesting depth exceeds limit ({MAX_RTF_GROUP_DEPTH})"
                    )));
                }
                p.flush_lead_byte(&state);
                stack.push(state.clone());
                ignorable_next = false;
                pos += 1;
            }
            b'}' => {
                p.flush_lead_byte(&state);
                let closing_dest = state.dest;
                let parent_dest = stack.last().map(|s| s.dest);
                if parent_dest != Some(closing_dest) {
                    match closing_dest {
                        RtfDest::FontEntry(fid) => {
                            let name = p
                                .cur_font_buf
                                .trim()
                                .trim_end_matches(';')
                                .trim()
                                .to_string();
                            if !name.is_empty() {
                                p.font_map.insert(fid, name);
                            }
                            p.cur_font_buf.clear();
                        }
                        RtfDest::Header => {
                            if !p.cur_runs.is_empty() {
                                p.flush_paragraph(&state);
                            }
                            if !p.cur_header_paras.is_empty() {
                                p.headers.push(HeaderFooter {
                                    is_footer: false,
                                    target: ApplyPageTarget::Both,
                                    paragraphs: std::mem::take(&mut p.cur_header_paras),
                                });
                            }
                        }
                        RtfDest::Footer => {
                            if !p.cur_runs.is_empty() {
                                p.flush_paragraph(&state);
                            }
                            if !p.cur_footer_paras.is_empty() {
                                p.footers.push(HeaderFooter {
                                    is_footer: true,
                                    target: ApplyPageTarget::Both,
                                    paragraphs: std::mem::take(&mut p.cur_footer_paras),
                                });
                            }
                        }
                        RtfDest::Footnote => {
                            if !p.cur_footnote_runs.is_empty() || p.cur_footnote_paras.is_empty() {
                                p.flush_paragraph(&state);
                            }
                            let paras = std::mem::take(&mut p.cur_footnote_paras);
                            let num = p.next_footnote_num;
                            p.next_footnote_num = p.next_footnote_num.saturating_add(1);
                            if let Some(parent) = stack.last() {
                                p.emit_control(
                                    InlineControl::Footnote(Box::new(FootnoteObject {
                                        number: num,
                                        is_endnote: false,
                                        paragraphs: paras,
                                    })),
                                    parent,
                                );
                            }
                        }
                        RtfDest::Field => {
                            let inst = std::mem::take(&mut p.field_inst);
                            let result = std::mem::take(&mut p.field_result);
                            let cs_id = p.field_cs_id;
                            if let Some(parent) = stack.last() {
                                if let Some(url) = parse_hyperlink_from_fldinst(&inst) {
                                    let display = if result.is_empty() {
                                        url.clone()
                                    } else {
                                        result
                                    };
                                    p.cur_runs.push(Run::control(
                                        cs_id,
                                        InlineControl::Field(FieldControl {
                                            kind: FieldKind::Hyperlink,
                                            name: display.clone(),
                                            command: url,
                                            instruction: String::new(),
                                            text: display,
                                        }),
                                    ));
                                    p.cur_para_shape_dirty = true;
                                } else if !result.is_empty() {
                                    for ch in result.chars() {
                                        p.emit_char(ch, parent);
                                    }
                                }
                            }
                        }
                        RtfDest::Pict => {
                            if let Some(pict) = p.pict.take() {
                                let img_bytes = decode_hex_bytes(&pict.hex);
                                if !img_bytes.is_empty() {
                                    let ext = if !pict.ext.is_empty() {
                                        pict.ext
                                    } else {
                                        detect_image_ext(&img_bytes).to_string()
                                    };
                                    let (def_w, def_h) = detect_image_dimensions_px(&img_bytes)
                                        .map(|(w, h)| {
                                            (
                                                HwpUnit::from_px(f64::from(w)),
                                                HwpUnit::from_px(f64::from(h)),
                                            )
                                        })
                                        .unwrap_or((
                                            HwpUnit::from_mm(40.0),
                                            HwpUnit::from_mm(30.0),
                                        ));
                                    let width = pict
                                        .picwgoal
                                        .filter(|&v| v > 0)
                                        .map(twips_to_hwp)
                                        .unwrap_or(def_w);
                                    let height = pict
                                        .pichgoal
                                        .filter(|&v| v > 0)
                                        .map(twips_to_hwp)
                                        .unwrap_or(def_h);
                                    let next_idx = p.doc_info.bin_data.len() + 1;
                                    let bin_id = push_bin_data(
                                        &mut p.doc_info,
                                        format!("rtf_image_{next_idx}.{ext}"),
                                        ext,
                                        img_bytes,
                                    );
                                    if let Some(parent) = stack.last() {
                                        p.emit_control(
                                            InlineControl::Picture(PictureObject {
                                                bin_item_id: bin_id,
                                                width,
                                                height,
                                                treat_as_char: true,
                                                wrap_mode: TextWrapMode::TopAndBottom,
                                                alt_text: String::new(),
                                            }),
                                            parent,
                                        );
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                state = stack.pop().unwrap_or_default();
                ignorable_next = false;
                pos += 1;
            }
            b'\\' => {
                pos += 1;
                if pos >= bytes.len() {
                    break;
                }
                let next = bytes[pos];
                match next {
                    b'\\' | b'{' | b'}' => {
                        pos += 1;
                        if p.skip_chars > 0 {
                            p.skip_chars -= 1;
                        } else {
                            p.flush_lead_byte(&state);
                            p.emit_char(char::from(next), &state);
                        }
                    }
                    b'*' => {
                        pos += 1;
                        ignorable_next = true;
                    }
                    b'\'' => {
                        pos += 1;
                        if pos + 2 <= bytes.len() {
                            let hex_str = std::str::from_utf8(&bytes[pos..pos + 2]).unwrap_or("00");
                            let val = u8::from_str_radix(hex_str, 16).unwrap_or(b'?');
                            pos += 2;
                            if p.skip_chars > 0 {
                                p.skip_chars -= 1;
                            } else if state.dest != RtfDest::Ignore {
                                p.emit_hex_byte(val, &state);
                            }
                        }
                    }
                    b'~' => {
                        pos += 1;
                        if p.skip_chars > 0 {
                            p.skip_chars -= 1;
                        } else {
                            p.flush_lead_byte(&state);
                            p.emit_char('\u{00A0}', &state);
                        }
                    }
                    b'_' => {
                        pos += 1;
                        if p.skip_chars > 0 {
                            p.skip_chars -= 1;
                        } else {
                            p.flush_lead_byte(&state);
                            p.emit_char('-', &state);
                        }
                    }
                    b'-' => {
                        pos += 1; // optional hyphen
                    }
                    b'\r' | b'\n' => {
                        pos += 1;
                        if next == b'\r' && pos < bytes.len() && bytes[pos] == b'\n' {
                            pos += 1;
                        }
                        p.flush_paragraph(&state);
                    }
                    c if c.is_ascii_alphabetic() => {
                        let start = pos;
                        while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
                            pos += 1;
                        }
                        let word = std::str::from_utf8(&bytes[start..pos]).unwrap_or("");
                        // Optional signed integer parameter
                        let mut param: Option<i32> = None;
                        if pos < bytes.len() && (bytes[pos] == b'-' || bytes[pos].is_ascii_digit())
                        {
                            let pstart = pos;
                            if bytes[pos] == b'-' {
                                pos += 1;
                            }
                            while pos < bytes.len() && bytes[pos].is_ascii_digit() {
                                pos += 1;
                            }
                            if let Ok(v) = std::str::from_utf8(&bytes[pstart..pos])
                                .unwrap_or("")
                                .parse::<i32>()
                            {
                                param = Some(v);
                            }
                        }
                        // Consume single optional trailing space delimiter
                        if pos < bytes.len() && bytes[pos] == b' ' {
                            pos += 1;
                        }

                        // Handle ignorable destinations (`\*`)
                        if ignorable_next {
                            ignorable_next = false;
                            if word == "fldinst" && state.dest == RtfDest::Field {
                                state.dest = RtfDest::FieldInst;
                                p.field_inst.clear();
                                continue;
                            }
                            state.dest = RtfDest::Ignore;
                            continue;
                        }

                        if state.dest == RtfDest::Ignore {
                            continue;
                        }

                        // Control word dispatch
                        match word {
                            "ansicpg" => {
                                if let Some(cp) = param {
                                    p.codepage = cp.max(0) as u32;
                                }
                            }
                            "fonttbl" => {
                                state.dest = RtfDest::FontTbl;
                            }
                            "colortbl" => {
                                state.dest = RtfDest::ColorTbl;
                            }
                            "info" => {
                                state.dest = RtfDest::Info;
                            }
                            "title" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoTitle;
                            }
                            "author" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoAuthor;
                            }
                            "subject" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoSubject;
                            }
                            "keywords" if state.dest == RtfDest::Info => {
                                state.dest = RtfDest::InfoKeywords;
                            }
                            "stylesheet" | "listtable" | "listoverridetable" | "revtbl"
                            | "rsidtbl" | "generator" | "xmlnstbl" | "themedata"
                            | "colorschememapping" | "latentstyles" | "datastore" | "pgdsctbl" => {
                                state.dest = RtfDest::Ignore;
                            }
                            "header" | "headerr" | "headerl" | "headerf" => {
                                state.dest = RtfDest::Header;
                                p.cur_header_paras.clear();
                            }
                            "footer" | "footerr" | "footerl" | "footerf" => {
                                state.dest = RtfDest::Footer;
                                p.cur_footer_paras.clear();
                            }
                            "footnote" => {
                                state.dest = RtfDest::Footnote;
                                p.cur_footnote_paras.clear();
                                p.cur_footnote_runs.clear();
                            }
                            "field" => {
                                state.dest = RtfDest::Field;
                                p.field_inst.clear();
                                p.field_result.clear();
                                p.field_cs_id = 0;
                            }
                            "fldinst" if state.dest == RtfDest::Field => {
                                state.dest = RtfDest::FieldInst;
                                p.field_inst.clear();
                            }
                            "fldrslt" if state.dest == RtfDest::Field => {
                                state.dest = RtfDest::FieldResult;
                                p.field_result.clear();
                            }
                            "pict" => {
                                state.dest = RtfDest::Pict;
                                p.pict = Some(RtfPictAccum::default());
                            }
                            "pngblip" if state.dest == RtfDest::Pict => {
                                if let Some(pic) = p.pict.as_mut() {
                                    pic.ext = "png".to_string();
                                }
                            }
                            "jpegblip" if state.dest == RtfDest::Pict => {
                                if let Some(pic) = p.pict.as_mut() {
                                    pic.ext = "jpeg".to_string();
                                }
                            }
                            "emfblip" if state.dest == RtfDest::Pict => {
                                if let Some(pic) = p.pict.as_mut() {
                                    pic.ext = "emf".to_string();
                                }
                            }
                            "picwgoal" if state.dest == RtfDest::Pict => {
                                if let Some(pic) = p.pict.as_mut() {
                                    pic.picwgoal = param;
                                }
                            }
                            "pichgoal" if state.dest == RtfDest::Pict => {
                                if let Some(pic) = p.pict.as_mut() {
                                    pic.pichgoal = param;
                                }
                            }
                            "red" if state.dest == RtfDest::ColorTbl => {
                                p.ct_r = param.unwrap_or(0).clamp(0, 255) as u8;
                                p.ct_has_rgb = true;
                            }
                            "green" if state.dest == RtfDest::ColorTbl => {
                                p.ct_g = param.unwrap_or(0).clamp(0, 255) as u8;
                                p.ct_has_rgb = true;
                            }
                            "blue" if state.dest == RtfDest::ColorTbl => {
                                p.ct_b = param.unwrap_or(0).clamp(0, 255) as u8;
                                p.ct_has_rgb = true;
                            }
                            "f" => {
                                let fid = param.unwrap_or(0);
                                if matches!(state.dest, RtfDest::FontTbl | RtfDest::FontEntry(_)) {
                                    state.dest = RtfDest::FontEntry(fid);
                                    p.cur_font_buf.clear();
                                } else {
                                    state.font_idx = fid;
                                }
                            }
                            "fcharset" => {
                                if let RtfDest::FontEntry(fid) = state.dest
                                    && let Some(cs) = param
                                {
                                    p.font_charsets.insert(fid, cs);
                                }
                            }
                            "uc" => {
                                state.uc = param.unwrap_or(1).max(0) as usize;
                            }
                            "u" => {
                                if let Some(val) = param {
                                    p.emit_unicode_code_unit(val, &state);
                                    p.skip_chars = state.uc;
                                }
                            }
                            "plain" => {
                                state.bold = false;
                                state.italic = false;
                                state.underline = false;
                                state.strikeout = false;
                                state.superscript = false;
                                state.subscript = false;
                                state.font_size_half_pt = 20;
                                state.color_idx = 0;
                                state.bg_color_idx = 0;
                            }
                            "pard" => {
                                state.alignment = Alignment::Left;
                                state.margin_left = HwpUnit::ZERO;
                                state.margin_right = HwpUnit::ZERO;
                                state.indent = HwpUnit::ZERO;
                                state.space_before = HwpUnit::ZERO;
                                state.space_after = HwpUnit::ZERO;
                                state.in_table = false;
                                state.outline_level = None;
                                state.page_break_before = false;
                            }
                            "b" => state.bold = param.unwrap_or(1) != 0,
                            "i" => state.italic = param.unwrap_or(1) != 0,
                            "ul" | "uld" | "uldb" | "ulw" => {
                                state.underline = param.unwrap_or(1) != 0;
                            }
                            "ulnone" => state.underline = false,
                            "strike" | "striked" => state.strikeout = param.unwrap_or(1) != 0,
                            "super" => {
                                state.superscript = true;
                                state.subscript = false;
                            }
                            "sub" => {
                                state.superscript = false;
                                state.subscript = true;
                            }
                            "nosupersub" => {
                                state.superscript = false;
                                state.subscript = false;
                            }
                            "fs" => {
                                if let Some(sz) = param
                                    && sz > 0
                                {
                                    state.font_size_half_pt = sz;
                                }
                            }
                            "cf" => {
                                state.color_idx = param.unwrap_or(0).max(0) as usize;
                            }
                            "cb" | "highlight" | "chcbpat" => {
                                state.bg_color_idx = param.unwrap_or(0).max(0) as usize;
                            }
                            "ql" => state.alignment = Alignment::Left,
                            "qr" => state.alignment = Alignment::Right,
                            "qc" => state.alignment = Alignment::Center,
                            "qj" => state.alignment = Alignment::Justify,
                            "li" => {
                                if let Some(v) = param {
                                    state.margin_left = twips_to_hwp(v);
                                }
                            }
                            "ri" => {
                                if let Some(v) = param {
                                    state.margin_right = twips_to_hwp(v);
                                }
                            }
                            "fi" => {
                                if let Some(v) = param {
                                    state.indent = twips_to_hwp(v);
                                }
                            }
                            "sb" => {
                                if let Some(v) = param {
                                    state.space_before = twips_to_hwp(v);
                                }
                            }
                            "sa" => {
                                if let Some(v) = param {
                                    state.space_after = twips_to_hwp(v);
                                }
                            }
                            "outlinelevel" => {
                                if let Some(lvl) = param
                                    && (0..=8).contains(&lvl)
                                {
                                    state.outline_level = Some(lvl as u8);
                                }
                            }
                            "pagebb" => state.page_break_before = true,
                            "paperw" => {
                                if let Some(v) = param
                                    && v > 0
                                {
                                    p.page_def.width = twips_to_hwp(v);
                                }
                            }
                            "paperh" => {
                                if let Some(v) = param
                                    && v > 0
                                {
                                    p.page_def.height = twips_to_hwp(v);
                                }
                            }
                            "landscape" => p.page_def.landscape = true,
                            "margl" => {
                                if let Some(v) = param {
                                    p.page_def.margins.left = twips_to_hwp(v);
                                }
                            }
                            "margr" => {
                                if let Some(v) = param {
                                    p.page_def.margins.right = twips_to_hwp(v);
                                }
                            }
                            "margt" => {
                                if let Some(v) = param {
                                    p.page_def.margins.top = twips_to_hwp(v);
                                }
                            }
                            "margb" => {
                                if let Some(v) = param {
                                    p.page_def.margins.bottom = twips_to_hwp(v);
                                }
                            }
                            "par" => p.flush_paragraph(&state),
                            "line" => p.emit_control(InlineControl::LineBreak, &state),
                            "tab" => p.emit_control(InlineControl::Tab, &state),
                            "page" => p.emit_control(InlineControl::PageBreak, &state),
                            // Table control words
                            "trowd" => {
                                p.cur_row_defs.clear();
                                p.pending_cell_def = RtfCellDef::default();
                                p.active_border_side = ActiveBorderSide::None;
                            }
                            "clbrdrt" => p.active_border_side = ActiveBorderSide::Top,
                            "clbrdrb" => p.active_border_side = ActiveBorderSide::Bottom,
                            "clbrdrl" => p.active_border_side = ActiveBorderSide::Left,
                            "clbrdrr" => p.active_border_side = ActiveBorderSide::Right,
                            "brdrs" | "brdrth" | "brdrdb" | "brdrdot" | "brdrdash" | "brdrnone"
                            | "brdrw" | "brdrcf" => {
                                p.apply_cell_border_prop(word, param);
                            }
                            "clcbpat" => {
                                if let Some(idx) = param
                                    && let Some(Some(col)) = p.colors.get(idx.max(0) as usize)
                                {
                                    p.pending_cell_def.border_fill.background_color = Some(*col);
                                }
                            }
                            "clvmgf" => p.pending_cell_def.v_merge_first = true,
                            "clvmrg" => p.pending_cell_def.v_merge_cont = true,
                            "clvertalt" => {
                                p.pending_cell_def.vertical_align = VerticalAlign::Top;
                            }
                            "clvertalc" => {
                                p.pending_cell_def.vertical_align = VerticalAlign::Center;
                            }
                            "clvertalb" => {
                                p.pending_cell_def.vertical_align = VerticalAlign::Bottom;
                            }
                            "cellx" => {
                                if let Some(x) = param {
                                    p.pending_cell_def.right_x_twips = x;
                                    p.cur_row_defs.push(p.pending_cell_def.clone());
                                    p.pending_cell_def = RtfCellDef::default();
                                    p.active_border_side = ActiveBorderSide::None;
                                }
                            }
                            "intbl" => state.in_table = true,
                            "cell" => p.flush_cell(&state),
                            "row" => p.flush_row(),
                            _ => {}
                        }
                    }
                    _ => {
                        pos += 1;
                    }
                }
            }
            b'\r' | b'\n' => {
                // Raw CR/LF in RTF source is ignored (whitespace formatting only)
                pos += 1;
            }
            _ => {
                pos += 1;
                if p.skip_chars > 0 {
                    p.skip_chars -= 1;
                } else if state.dest != RtfDest::Ignore {
                    if b >= 0x80 {
                        p.emit_hex_byte(b, &state);
                    } else {
                        p.flush_lead_byte(&state);
                        p.emit_char(char::from(b), &state);
                    }
                }
            }
        }
    }

    p.flush_lead_byte(&state);
    if !p.cur_runs.is_empty() {
        p.flush_paragraph(&state);
    }
    if !p.pending_table_rows.is_empty() {
        p.flush_pending_table();
    }
    if p.body_paras.is_empty() {
        p.body_paras.push(Paragraph::default());
    }

    // Normalize landscape width/height convention if needed
    if p.page_def.landscape && p.page_def.width.raw() > p.page_def.height.raw() {
        std::mem::swap(&mut p.page_def.width, &mut p.page_def.height);
    }

    let section = Section {
        index: 0,
        page_def: p.page_def,
        column_def: ColumnDef::default(),
        vertical_mode: Default::default(),
        headers: p.headers,
        footers: p.footers,
        master_pages: Vec::new(),
        paragraphs: p.body_paras,
    };

    Ok(Document {
        format: DocumentFormat::Synthetic,
        version: DocumentVersion::default(),
        summary: p.summary,
        doc_info: p.doc_info,
        sections: vec![section],
        unsupported_elements: Vec::new(),
    })
}

// ─────────────────────────────────────────────────────────────────────────────
// RTF 1.9 Exporter (`\ansicpg949` Korean + Unicode)
// ─────────────────────────────────────────────────────────────────────────────

struct RtfExporter<'a> {
    doc: &'a Document,
    color_table: Vec<ColorRef>,
    font_indices: BTreeMap<u16, usize>,
    font_names: Vec<String>,
}

impl<'a> RtfExporter<'a> {
    fn new(doc: &'a Document) -> Self {
        let mut exp = Self {
            doc,
            color_table: Vec::new(),
            font_indices: BTreeMap::new(),
            font_names: Vec::new(),
        };
        // Pre-populate fonts
        for f in &doc.doc_info.fonts {
            let idx = exp.font_names.len();
            exp.font_indices.insert(f.id, idx);
            exp.font_names.push(f.name.clone());
        }
        if exp.font_names.is_empty() {
            exp.font_indices.insert(0, 0);
            exp.font_names.push("함초롬바탕".to_string());
        }
        // Pre-collect all colors used in char_shapes and border_fills
        exp.ensure_color(ColorRef::BLACK);
        for cs in &doc.doc_info.char_shapes {
            exp.ensure_color(cs.text_color);
            if let Some(bg) = cs.shade_color {
                exp.ensure_color(bg);
            }
        }
        for bf in &doc.doc_info.border_fills {
            exp.ensure_color(bf.left.color);
            exp.ensure_color(bf.right.color);
            exp.ensure_color(bf.top.color);
            exp.ensure_color(bf.bottom.color);
            if let Some(bg) = bf.background_color {
                exp.ensure_color(bg);
            }
        }
        exp
    }

    /// 1-based color table index (index 0 is RTF auto color `;`).
    fn ensure_color(&mut self, col: ColorRef) -> usize {
        if let Some(pos) = self.color_table.iter().position(|&c| c == col) {
            return pos + 1;
        }
        self.color_table.push(col);
        self.color_table.len()
    }

    fn color_index(&self, col: ColorRef) -> usize {
        self.color_table
            .iter()
            .position(|&c| c == col)
            .map(|i| i + 1)
            .unwrap_or(1)
    }

    fn font_index(&self, font_id: u16) -> usize {
        self.font_indices.get(&font_id).copied().unwrap_or(0)
    }

    fn emit_text_runs(&self, out: &mut String, p: &Paragraph, allow_footnotes: bool) {
        for run in &p.runs {
            let cs = self.doc.doc_info.char_shape(run.char_shape_id);
            if !run.text.is_empty() {
                out.push('{');
                self.emit_char_props(out, &cs);
                encode_rtf_text(out, &run.text);
                out.push('}');
            }
            if let Some(ctrl) = &run.control {
                match ctrl {
                    InlineControl::Tab => out.push_str("\\tab "),
                    InlineControl::LineBreak => out.push_str("\\line "),
                    InlineControl::PageBreak => out.push_str("\\page "),
                    InlineControl::Field(f) => {
                        let display = if !f.text.is_empty() {
                            &f.text
                        } else if !f.instruction.is_empty() {
                            &f.instruction
                        } else {
                            &f.name
                        };
                        if f.kind == FieldKind::Hyperlink {
                            let url = f.command.split(';').next().unwrap_or(&f.command);
                            out.push_str("{\\field{\\*\\fldinst HYPERLINK \"");
                            encode_rtf_text(out, url);
                            out.push_str("\"}{\\fldrslt ");
                            self.emit_char_props(out, &cs);
                            encode_rtf_text(out, display);
                            out.push_str("}}");
                        } else if !display.is_empty() {
                            out.push('{');
                            self.emit_char_props(out, &cs);
                            encode_rtf_text(out, display);
                            out.push('}');
                        }
                    }
                    InlineControl::Footnote(fn_obj) if allow_footnotes => {
                        out.push_str("{\\footnote\\pard\\plain ");
                        for (idx, fp) in fn_obj.paragraphs.iter().enumerate() {
                            if idx > 0 {
                                out.push_str("\\par ");
                            }
                            self.emit_text_runs(out, fp, false);
                        }
                        out.push('}');
                    }
                    InlineControl::Picture(pic) => {
                        if let Some(item) = self
                            .doc
                            .doc_info
                            .bin_data
                            .iter()
                            .find(|b| b.id == pic.bin_item_id)
                        {
                            let ext = detect_image_ext(&item.data);
                            let blip = match ext {
                                "jpeg" => "\\jpegblip",
                                "emf" => "\\emfblip",
                                _ => "\\pngblip",
                            };
                            let (px_w, px_h) =
                                detect_image_dimensions_px(&item.data).unwrap_or((100, 100));
                            let wgoal = hwp_to_twips(pic.width).max(144);
                            let hgoal = hwp_to_twips(pic.height).max(144);
                            out.push_str(&format!(
                                "{{\\pict{blip}\\picw{px_w}\\pich{px_h}\\picwgoal{wgoal}\\pichgoal{hgoal} "
                            ));
                            for &byte in &item.data {
                                out.push_str(&format!("{byte:02x}"));
                            }
                            out.push('}');
                        }
                    }
                    InlineControl::Equation(eq) => {
                        out.push('{');
                        self.emit_char_props(out, &cs);
                        encode_rtf_text(out, &eq.script);
                        out.push('}');
                    }
                    InlineControl::TextBox(tb) => {
                        for tp in &tb.paragraphs {
                            self.emit_text_runs(out, tp, false);
                        }
                    }
                    InlineControl::Shape(sh) => {
                        for sp in &sh.paragraphs {
                            self.emit_text_runs(out, sp, false);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn emit_char_props(&self, out: &mut String, cs: &CharShape) {
        let fi = self.font_index(cs.font_ids[0]);
        let fs = (cs.base_size.to_pt() * 2.0).round().max(2.0) as i32;
        out.push_str(&format!("\\f{fi}\\fs{fs}"));
        if cs.bold {
            out.push_str("\\b");
        }
        if cs.italic {
            out.push_str("\\i");
        }
        if cs.underline != UnderlineKind::None {
            out.push_str("\\ul");
        }
        if cs.strikeout {
            out.push_str("\\strike");
        }
        if cs.superscript {
            out.push_str("\\super");
        } else if cs.subscript {
            out.push_str("\\sub");
        }
        if cs.text_color != ColorRef::BLACK {
            out.push_str(&format!("\\cf{}", self.color_index(cs.text_color)));
        }
        if let Some(bg) = cs.shade_color {
            out.push_str(&format!("\\highlight{}", self.color_index(bg)));
        }
        out.push(' ');
    }

    fn emit_para_props(&self, out: &mut String, p: &Paragraph, in_table: bool) {
        let ps = self.doc.doc_info.para_shape(p.para_shape_id);
        out.push_str("\\pard");
        if in_table {
            out.push_str("\\intbl");
        }
        match ps.alignment {
            Alignment::Left => out.push_str("\\ql"),
            Alignment::Right => out.push_str("\\qr"),
            Alignment::Center => out.push_str("\\qc"),
            Alignment::Justify | Alignment::Distribute | Alignment::DistributeSpace => {
                out.push_str("\\qj");
            }
        }
        if ps.margin_left.raw() != 0 {
            out.push_str(&format!("\\li{}", hwp_to_twips(ps.margin_left)));
        }
        if ps.margin_right.raw() != 0 {
            out.push_str(&format!("\\ri{}", hwp_to_twips(ps.margin_right)));
        }
        if ps.indent.raw() != 0 {
            out.push_str(&format!("\\fi{}", hwp_to_twips(ps.indent)));
        }
        if ps.space_before.raw() != 0 {
            out.push_str(&format!("\\sb{}", hwp_to_twips(ps.space_before)));
        }
        if ps.space_after.raw() != 0 {
            out.push_str(&format!("\\sa{}", hwp_to_twips(ps.space_after)));
        }
        if ps.heading_kind == HeadingKind::Outline {
            out.push_str(&format!("\\outlinelevel{}", ps.heading_level.min(5)));
        }
        if p.page_break || ps.page_break_before {
            out.push_str("\\pagebb");
        }
        out.push(' ');
    }

    fn emit_table(&self, out: &mut String, tbl: &Table) {
        let ncols = usize::from(tbl.col_count.max(1));
        let def_w = HwpUnit::new(tbl.width.raw().max(1000) / (ncols as i32));
        let mut col_widths = vec![def_w; ncols];
        for row in &tbl.rows {
            for cell in &row.cells {
                if cell.col_span <= 1 && (cell.col as usize) < ncols && cell.width.raw() > 0 {
                    col_widths[cell.col as usize] = cell.width;
                }
            }
        }
        let mut col_cum_twips = Vec::with_capacity(ncols);
        let mut acc = 0i32;
        for cw in &col_widths {
            acc += hwp_to_twips(*cw).max(200);
            col_cum_twips.push(acc);
        }

        #[derive(Clone)]
        struct ActiveVSpan {
            remaining: u16,
            col_span: u16,
            border_fill_id: u16,
            is_origin: bool,
        }
        let mut active_vspans: Vec<Option<ActiveVSpan>> = vec![None; ncols];

        for row in &tbl.rows {
            let mut by_col: BTreeMap<usize, &TableCell> = BTreeMap::new();
            for cell in &row.cells {
                by_col.insert(cell.col as usize, cell);
            }

            // Build row header definitions (\trowd ... \cellxN) and cell contents
            out.push_str("\\trowd\\trgaph108");
            let mut row_cells_to_emit: Vec<Option<&TableCell>> = Vec::new();
            let mut c = 0usize;
            while c < ncols {
                if let Some(vs) = active_vspans[c].clone() {
                    let span = usize::from(vs.col_span.max(1));
                    if vs.is_origin {
                        let bf = self.doc.doc_info.border_fill(vs.border_fill_id);
                        self.emit_rtf_cell_borders(out, &bf);
                        if let Some(bg) = bf.background_color {
                            out.push_str(&format!("\\clcbpat{}", self.color_index(bg)));
                        }
                        out.push_str("\\clvmrg");
                        let end_idx = (c + span - 1).min(ncols - 1);
                        out.push_str(&format!("\\cellx{}", col_cum_twips[end_idx]));
                        row_cells_to_emit.push(None);
                    }
                    for cell_slot in active_vspans.iter_mut().take((c + span).min(ncols)).skip(c) {
                        if let Some(slot) = cell_slot {
                            if slot.remaining <= 1 {
                                *cell_slot = None;
                            } else {
                                slot.remaining -= 1;
                            }
                        }
                    }
                    c += span;
                    continue;
                }

                if let Some(&cell) = by_col.get(&c) {
                    let cs = usize::from(cell.col_span.max(1));
                    let rs = cell.row_span.max(1);
                    let bf = self.doc.doc_info.border_fill(cell.border_fill_id);
                    self.emit_rtf_cell_borders(out, &bf);
                    if let Some(bg) = bf.background_color {
                        out.push_str(&format!("\\clcbpat{}", self.color_index(bg)));
                    }
                    match cell.vertical_align {
                        VerticalAlign::Top => out.push_str("\\clvertalt"),
                        VerticalAlign::Center => out.push_str("\\clvertalc"),
                        VerticalAlign::Bottom => out.push_str("\\clvertalb"),
                    }
                    if rs > 1 {
                        out.push_str("\\clvmgf");
                        for (k, slot) in active_vspans
                            .iter_mut()
                            .enumerate()
                            .take((c + cs).min(ncols))
                            .skip(c)
                        {
                            *slot = Some(ActiveVSpan {
                                remaining: rs - 1,
                                col_span: cs as u16,
                                border_fill_id: cell.border_fill_id,
                                is_origin: k == c,
                            });
                        }
                    }
                    let end_idx = (c + cs - 1).min(ncols - 1);
                    out.push_str(&format!("\\cellx{}", col_cum_twips[end_idx]));
                    row_cells_to_emit.push(Some(cell));
                    c += cs;
                } else {
                    out.push_str(&format!("\\cellx{}", col_cum_twips[c]));
                    row_cells_to_emit.push(None);
                    c += 1;
                }
            }
            out.push('\n');

            for cell_opt in row_cells_to_emit {
                if let Some(cell) = cell_opt {
                    if cell.paragraphs.is_empty() {
                        out.push_str("\\pard\\intbl ");
                    } else {
                        for (pi, cp) in cell.paragraphs.iter().enumerate() {
                            if pi > 0 {
                                out.push_str("\\par ");
                            }
                            self.emit_para_props(out, cp, true);
                            self.emit_text_runs(out, cp, false);
                        }
                    }
                } else {
                    out.push_str("\\pard\\intbl ");
                }
                out.push_str("\\cell\n");
            }
            out.push_str("\\row\n");
        }
    }

    fn emit_rtf_cell_borders(&self, out: &mut String, bf: &BorderFill) {
        let mut emit_side = |cmd: &str, e: &BorderEdge| {
            out.push_str(cmd);
            match e.kind {
                BorderLineKind::None => {
                    out.push_str("\\brdrnone");
                    return;
                }
                BorderLineKind::DoubleSlim => out.push_str("\\brdrdb"),
                BorderLineKind::Dot | BorderLineKind::CircleDot => out.push_str("\\brdrdot"),
                BorderLineKind::Dash | BorderLineKind::LongDash => out.push_str("\\brdrdash"),
                _ => out.push_str("\\brdrs"),
            }
            let w = hwp_to_twips(e.width).max(10);
            out.push_str(&format!("\\brdrw{w}\\brdrcf{}", self.color_index(e.color)));
        };
        emit_side("\\clbrdrt", &bf.top);
        emit_side("\\clbrdrl", &bf.left);
        emit_side("\\clbrdrb", &bf.bottom);
        emit_side("\\clbrdrr", &bf.right);
    }
}

/// Encode UTF-8 text into RTF 1.9 (`\ansicpg949`), emitting `\uc2\uN\'xx\'yy` for CP949-encodable
/// characters (Hangul & KS X 1001 symbols) and `\uc1\uN?` for other non-ASCII Unicode characters.
fn encode_rtf_text(out: &mut String, s: &str) {
    let mut cur_uc = 1u8;
    for ch in s.chars() {
        let cp = ch as u32;
        if cp < 0x80 {
            match ch {
                '\\' => out.push_str("\\\\"),
                '{' => out.push_str("\\{"),
                '}' => out.push_str("\\}"),
                '\t' => out.push_str("\\tab "),
                '\n' => out.push_str("\\line "),
                '\r' => {}
                c if cp >= 0x20 => out.push(c),
                _ => {}
            }
        } else if cp <= 0xFFFF {
            let signed = (cp as u16) as i16;
            if let Some((b1, b2)) = cp949_encode_char(ch) {
                if cur_uc != 2 {
                    out.push_str("\\uc2");
                    cur_uc = 2;
                }
                out.push_str(&format!("\\u{signed}\\'{b1:02x}\\'{b2:02x}"));
            } else {
                if cur_uc != 1 {
                    out.push_str("\\uc1");
                    cur_uc = 1;
                }
                out.push_str(&format!("\\u{signed}?"));
            }
        } else {
            // Non-BMP: UTF-16 surrogate pair
            if cur_uc != 1 {
                out.push_str("\\uc1");
                cur_uc = 1;
            }
            let mut buf = [0u16; 2];
            for unit in ch.encode_utf16(&mut buf) {
                let signed = (*unit) as i16;
                out.push_str(&format!("\\u{signed}?"));
            }
        }
    }
    if cur_uc != 1 {
        out.push_str("\\uc1 ");
    }
}

/// Export an `hwp2x` [`Document`] to a deterministic Korean RTF 1.9 (`\ansicpg949`) byte vector.
pub fn export_rtf(doc: &Document) -> Result<Vec<u8>> {
    let exp = RtfExporter::new(doc);
    let mut out = String::from("{\\rtf1\\ansi\\ansicpg949\\deff0\\nouicompat\n");

    // Font table
    out.push_str("{\\fonttbl");
    for (idx, name) in exp.font_names.iter().enumerate() {
        out.push_str(&format!("{{\\f{idx}\\fnil\\fcharset129 "));
        encode_rtf_text(&mut out, name);
        out.push_str(";}");
    }
    out.push_str("}\n");

    // Color table (entry 0 is auto `;`)
    out.push_str("{\\colortbl ;");
    for col in &exp.color_table {
        out.push_str(&format!("\\red{}\\green{}\\blue{};", col.r, col.g, col.b));
    }
    out.push_str("}\n");

    // Document info metadata
    if !doc.summary.title.is_empty()
        || !doc.summary.author.is_empty()
        || !doc.summary.subject.is_empty()
        || !doc.summary.keywords.is_empty()
    {
        out.push_str("{\\info");
        if !doc.summary.title.is_empty() {
            out.push_str("{\\title ");
            encode_rtf_text(&mut out, &doc.summary.title);
            out.push('}');
        }
        if !doc.summary.author.is_empty() {
            out.push_str("{\\author ");
            encode_rtf_text(&mut out, &doc.summary.author);
            out.push('}');
        }
        if !doc.summary.subject.is_empty() {
            out.push_str("{\\subject ");
            encode_rtf_text(&mut out, &doc.summary.subject);
            out.push('}');
        }
        if !doc.summary.keywords.is_empty() {
            out.push_str("{\\keywords ");
            encode_rtf_text(&mut out, &doc.summary.keywords);
            out.push('}');
        }
        out.push_str("}\n");
    }

    // Page setup from first section
    let first_sec = doc.sections.first();
    let pd = first_sec.map(|s| s.page_def).unwrap_or_default();
    out.push_str(&format!(
        "\\paperw{}\\paperh{}\\margl{}\\margr{}\\margt{}\\margb{}",
        hwp_to_twips(pd.effective_width()).max(1440),
        hwp_to_twips(pd.effective_height()).max(1440),
        hwp_to_twips(pd.margins.left).max(0),
        hwp_to_twips(pd.margins.right).max(0),
        hwp_to_twips(pd.margins.top).max(0),
        hwp_to_twips(pd.margins.bottom).max(0),
    ));
    if pd.landscape {
        out.push_str("\\landscape");
    }
    out.push('\n');

    // Headers & footers
    if let Some(sec) = first_sec {
        if let Some(h) = sec.headers.first() {
            out.push_str("{\\header ");
            for (idx, hp) in h.paragraphs.iter().enumerate() {
                if idx > 0 {
                    out.push_str("\\par ");
                }
                exp.emit_para_props(&mut out, hp, false);
                exp.emit_text_runs(&mut out, hp, false);
            }
            out.push_str("}\n");
        }
        if let Some(f) = sec.footers.first() {
            out.push_str("{\\footer ");
            for (idx, fp) in f.paragraphs.iter().enumerate() {
                if idx > 0 {
                    out.push_str("\\par ");
                }
                exp.emit_para_props(&mut out, fp, false);
                exp.emit_text_runs(&mut out, fp, false);
            }
            out.push_str("}\n");
        }
    }

    // Body content across sections
    for (s_idx, sec) in doc.sections.iter().enumerate() {
        if s_idx > 0 {
            out.push_str("\\sect\n");
        }
        for p in &sec.paragraphs {
            // Standalone table paragraph
            if p.runs.len() == 1
                && p.runs[0].text.is_empty()
                && let Some(InlineControl::Table(tbl)) = &p.runs[0].control
            {
                exp.emit_table(&mut out, tbl);
                continue;
            }
            let has_table = p
                .runs
                .iter()
                .any(|r| matches!(r.control, Some(InlineControl::Table(_))));
            exp.emit_para_props(&mut out, p, false);
            exp.emit_text_runs(&mut out, p, true);
            out.push_str("\\par\n");
            if has_table {
                for tbl in p.tables() {
                    exp.emit_table(&mut out, tbl);
                }
            }
        }
    }

    out.push_str("}\n");
    Ok(out.into_bytes())
}
