use crate::error::{Hwp2xError, Result};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};
use ttf_parser::Face;

/// High-level typographic family category for deterministic system font fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(usize)]
pub enum FontCategory {
    CjkSerif = 0,
    CjkSans = 1,
    LatinSerif = 2,
    LatinSans = 3,
    Monospace = 4,
}

impl FontCategory {
    #[inline(always)]
    const fn cache_index(self, bold: bool) -> usize {
        (self as usize) * 2 + (bold as usize)
    }
}

/// Exact OpenType vertical & em-square metrics extracted from a loaded font face (`OS/2` / `hhea` / `head`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OpenTypeFontMetrics {
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub units_per_em: u16,
    pub ascender_ratio: f64,
    pub descender_ratio: f64,
    pub line_gap_ratio: f64,
}

impl OpenTypeFontMetrics {
    /// Extract exact OpenType vertical metrics directly from a parsed `ttf_parser::Face`,
    /// honoring OpenType `OS/2` `USE_TYPO_METRICS` (`fsSelection` bit 7) and CJK `sTypoAscender`
    /// when `hhea.ascender` stores WinAscent-style extended bounding boxes.
    pub fn from_face(face: &Face<'_>) -> Self {
        let units_per_em = face.units_per_em().max(1);
        let upem = f64::from(units_per_em);
        let hhea_asc = face.ascender();
        let use_typo_flag = face
            .tables()
            .os2
            .is_some_and(|os2| os2.use_typographic_metrics());
        let prefer_typo = use_typo_flag || f64::from(hhea_asc) > upem * 1.05;

        let ascender = if prefer_typo {
            face.typographic_ascender()
                .filter(|&a| a > 0)
                .unwrap_or(hhea_asc)
        } else {
            hhea_asc
        };
        let descender = if prefer_typo {
            face.typographic_descender()
                .filter(|&d| d < 0)
                .unwrap_or_else(|| face.descender())
        } else {
            face.descender()
        };
        let line_gap = if prefer_typo {
            face.typographic_line_gap()
                .unwrap_or_else(|| face.line_gap())
        } else {
            face.line_gap()
        };

        Self {
            ascender,
            descender,
            line_gap,
            units_per_em,
            ascender_ratio: f64::from(ascender) / upem,
            descender_ratio: f64::from(descender) / upem,
            line_gap_ratio: f64::from(line_gap) / upem,
        }
    }

    /// Fallback typographic metrics matching typical Korean/Latin 1000-UPEM OpenType faces
    /// when no system font file is installed in the environment.
    pub fn fallback_for(category: FontCategory) -> Self {
        match category {
            FontCategory::CjkSerif | FontCategory::CjkSans => Self {
                ascender: 880,
                descender: -120,
                line_gap: 0,
                units_per_em: 1000,
                ascender_ratio: 0.88,
                descender_ratio: -0.12,
                line_gap_ratio: 0.0,
            },
            FontCategory::LatinSerif => Self {
                ascender: 891,
                descender: -216,
                line_gap: 0,
                units_per_em: 1000,
                ascender_ratio: 0.891,
                descender_ratio: -0.216,
                line_gap_ratio: 0.0,
            },
            FontCategory::LatinSans | FontCategory::Monospace => Self {
                ascender: 905,
                descender: -212,
                line_gap: 0,
                units_per_em: 1000,
                ascender_ratio: 0.905,
                descender_ratio: -0.212,
                line_gap_ratio: 0.0,
            },
        }
    }

    /// Exact baseline offset from the top of the glyph box in CSS px (`ascender / upem * font_size_px`),
    /// clamped to `[0.70, 1.05] * font_size_px` to guard against pathological font headers.
    #[inline]
    pub fn baseline_offset_px(&self, font_size_px: f64) -> f64 {
        font_size_px * self.ascender_ratio.clamp(0.70, 1.05)
    }

    /// Total natural line-height ratio `(ascender - descender + line_gap) / units_per_em`.
    #[inline]
    pub fn line_height_ratio(&self) -> f64 {
        (f64::from(self.ascender) - f64::from(self.descender) + f64::from(self.line_gap))
            / f64::from(self.units_per_em.max(1))
    }
}

/// Loaded system font face paired with its exact OpenType metrics and source path.
pub struct SystemFaceSlot {
    pub path: &'static str,
    pub face_index: u32,
    pub face: Face<'static>,
    pub metrics: OpenTypeFontMetrics,
    pub(crate) data: &'static [u8],
}

/// Process-wide **lazy** system font catalog used by `FontEnvironment` and `font_metrics`.
/// Each category/weight/style slot loads its `.ttf`/`.ttc`/`.otf` file on demand via its own `OnceLock`,
/// eliminating cold CLI startup latency from unused font families.
pub struct SystemFontCatalog {
    cjk_serif_regular: OnceLock<Option<SystemFaceSlot>>,
    cjk_serif_bold: OnceLock<Option<SystemFaceSlot>>,
    cjk_sans_regular: OnceLock<Option<SystemFaceSlot>>,
    cjk_sans_bold: OnceLock<Option<SystemFaceSlot>>,
    latin_serif_regular: OnceLock<Option<SystemFaceSlot>>,
    latin_serif_bold: OnceLock<Option<SystemFaceSlot>>,
    latin_serif_italic: OnceLock<Option<SystemFaceSlot>>,
    latin_serif_bold_italic: OnceLock<Option<SystemFaceSlot>>,
    latin_sans_regular: OnceLock<Option<SystemFaceSlot>>,
    latin_sans_bold: OnceLock<Option<SystemFaceSlot>>,
    latin_sans_italic: OnceLock<Option<SystemFaceSlot>>,
    latin_sans_bold_italic: OnceLock<Option<SystemFaceSlot>>,
    mono_regular: OnceLock<Option<SystemFaceSlot>>,
    mono_bold: OnceLock<Option<SystemFaceSlot>>,
    mono_italic: OnceLock<Option<SystemFaceSlot>>,
    mono_bold_italic: OnceLock<Option<SystemFaceSlot>>,
    unicode_fallback: OnceLock<Option<SystemFaceSlot>>,
}

static SYSTEM_CATALOG: SystemFontCatalog = SystemFontCatalog {
    cjk_serif_regular: OnceLock::new(),
    cjk_serif_bold: OnceLock::new(),
    cjk_sans_regular: OnceLock::new(),
    cjk_sans_bold: OnceLock::new(),
    latin_serif_regular: OnceLock::new(),
    latin_serif_bold: OnceLock::new(),
    latin_serif_italic: OnceLock::new(),
    latin_serif_bold_italic: OnceLock::new(),
    latin_sans_regular: OnceLock::new(),
    latin_sans_bold: OnceLock::new(),
    latin_sans_italic: OnceLock::new(),
    latin_sans_bold_italic: OnceLock::new(),
    mono_regular: OnceLock::new(),
    mono_bold: OnceLock::new(),
    mono_italic: OnceLock::new(),
    mono_bold_italic: OnceLock::new(),
    unicode_fallback: OnceLock::new(),
};

/// Cached `(FontCategory, bold) -> OpenTypeFontMetrics` table for zero-allocation hot lookups.
static METRICS_CACHE: [OnceLock<OpenTypeFontMetrics>; 10] = [const { OnceLock::new() }; 10];

/// Maximum single font file size accepted when loading from `HWP2X_FONT_DIR` (64 MiB DoS cap).
const MAX_OVERRIDE_FONT_BYTES: u64 = 64 * 1024 * 1024;

/// Safely load the first valid OpenType/TrueType face matching any filename in `override_names`
/// under `dir`, returning `None` on missing, oversized, or malformed files.
pub(crate) fn load_face_from_dir(
    dir: &std::path::Path,
    override_names: &[(&str, u32)],
) -> Option<SystemFaceSlot> {
    for &(filename, face_index) in override_names {
        let candidate = dir.join(filename);
        let Ok(meta) = std::fs::metadata(&candidate) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_OVERRIDE_FONT_BYTES {
            continue;
        }
        if let Ok(data) = std::fs::read(&candidate)
            && Face::parse(&data, face_index).is_ok()
        {
            let leaked_data: &'static [u8] = Box::leak(data.into_boxed_slice());
            if let Ok(face) = Face::parse(leaked_data, face_index) {
                let metrics = OpenTypeFontMetrics::from_face(&face);
                let leaked_path: &'static str =
                    Box::leak(candidate.to_string_lossy().into_owned().into_boxed_str());
                return Some(SystemFaceSlot {
                    path: leaked_path,
                    face_index,
                    face,
                    metrics,
                    data: leaked_data,
                });
            }
        }
    }
    None
}

fn load_first_slot_with_override(
    override_names: &[(&str, u32)],
    candidates: &[(&'static str, u32)],
) -> Option<SystemFaceSlot> {
    if let Some(dir_os) = std::env::var_os("HWP2X_FONT_DIR")
        && !dir_os.is_empty()
    {
        let dir = std::path::PathBuf::from(dir_os);
        if let Some(slot) = load_face_from_dir(&dir, override_names) {
            return Some(slot);
        }
    }
    load_first_slot(candidates)
}

fn load_first_slot(candidates: &[(&'static str, u32)]) -> Option<SystemFaceSlot> {
    for &(path, face_index) in candidates {
        if let Ok(data) = std::fs::read(path)
            && Face::parse(&data, face_index).is_ok()
        {
            let leaked: &'static [u8] = Box::leak(data.into_boxed_slice());
            if let Ok(face) = Face::parse(leaked, face_index) {
                let metrics = OpenTypeFontMetrics::from_face(&face);
                return Some(SystemFaceSlot {
                    path,
                    face_index,
                    face,
                    metrics,
                    data: leaked,
                });
            }
        }
    }
    None
}

impl SystemFontCatalog {
    #[inline]
    pub fn cjk_serif_regular(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .cjk_serif_regular
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("NotoSerifCJK-Regular.ttc", 2),
                        ("NotoSerifCJK-Regular.ttc", 0),
                        ("NotoSerifKR-Regular.otf", 0),
                        ("NotoSerifKR-Regular.ttf", 0),
                        ("HCRBatang.ttf", 0),
                        ("Batang.ttf", 0),
                        ("cjk_serif_regular.ttf", 0),
                        ("cjk_serif_regular.otf", 0),
                    ],
                    &[
                        ("/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc", 2),
                        ("/usr/share/fonts/opentype/noto/NotoSerifCJK-Regular.ttc", 0),
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
                        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
                        ("/System/Library/Fonts/Supplemental/AppleMyungjo.ttf", 0),
                        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
                        ("C:\\Windows\\Fonts\\batang.ttc", 0),
                        ("C:\\Windows\\Fonts\\malgun.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn cjk_serif_bold(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .cjk_serif_bold
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("NotoSerifCJK-Bold.ttc", 2),
                        ("NotoSerifCJK-Bold.ttc", 0),
                        ("NotoSerifKR-Bold.otf", 0),
                        ("NotoSerifKR-Bold.ttf", 0),
                        ("HCRBatang-Bold.ttf", 0),
                        ("cjk_serif_bold.ttf", 0),
                        ("cjk_serif_bold.otf", 0),
                    ],
                    &[
                        ("/usr/share/fonts/opentype/noto/NotoSerifCJK-Bold.ttc", 2),
                        ("/usr/share/fonts/opentype/noto/NotoSerifCJK-Bold.ttc", 0),
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 2),
                        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
                        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 6),
                        ("/System/Library/Fonts/Supplemental/AppleMyungjo.ttf", 0),
                        ("C:\\Windows\\Fonts\\malgunbd.ttf", 0),
                        ("C:\\Windows\\Fonts\\batang.ttc", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn cjk_sans_regular(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .cjk_sans_regular
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("NotoSansCJK-Regular.ttc", 2),
                        ("NotoSansCJK-Regular.ttc", 0),
                        ("NotoSansKR-Regular.otf", 0),
                        ("NotoSansKR-Regular.ttf", 0),
                        ("HCRDotum.ttf", 0),
                        ("Malgun.ttf", 0),
                        ("cjk_sans_regular.ttf", 0),
                        ("cjk_sans_regular.otf", 0),
                    ],
                    &[
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 2),
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc", 0),
                        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 2),
                        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
                        ("/System/Library/Fonts/Supplemental/AppleMyungjo.ttf", 0),
                        ("C:\\Windows\\Fonts\\malgun.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn cjk_sans_bold(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .cjk_sans_bold
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("NotoSansCJK-Bold.ttc", 2),
                        ("NotoSansCJK-Bold.ttc", 0),
                        ("NotoSansKR-Bold.otf", 0),
                        ("NotoSansKR-Bold.ttf", 0),
                        ("HCRDotum-Bold.ttf", 0),
                        ("Malgunbd.ttf", 0),
                        ("cjk_sans_bold.ttf", 0),
                        ("cjk_sans_bold.otf", 0),
                    ],
                    &[
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 2),
                        ("/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc", 0),
                        ("/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc", 0),
                        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 6),
                        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
                        ("C:\\Windows\\Fonts\\malgunbd.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn latin_serif_regular(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_serif_regular
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSerif-Regular.ttf", 0),
                        ("Times New Roman.ttf", 0),
                        ("DejaVuSerif.ttf", 0),
                        ("latin_serif_regular.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSerif-Regular.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/dejavu/DejaVuSerif.ttf", 0),
                        ("/usr/share/fonts/truetype/freefont/FreeSerif.ttf", 0),
                        ("/System/Library/Fonts/Supplemental/Times New Roman.ttf", 0),
                        ("/System/Library/Fonts/Times.ttc", 0),
                        ("C:\\Windows\\Fonts\\times.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn latin_serif_bold(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_serif_bold
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSerif-Bold.ttf", 0),
                        ("Times New Roman Bold.ttf", 0),
                        ("DejaVuSerif-Bold.ttf", 0),
                        ("latin_serif_bold.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSerif-Bold.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/dejavu/DejaVuSerif-Bold.ttf", 0),
                        ("/usr/share/fonts/truetype/freefont/FreeSerifBold.ttf", 0),
                        (
                            "/System/Library/Fonts/Supplemental/Times New Roman Bold.ttf",
                            0,
                        ),
                        ("/System/Library/Fonts/Times.ttc", 1),
                        ("C:\\Windows\\Fonts\\timesbd.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub(crate) fn latin_serif_italic(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_serif_italic
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSerif-Italic.ttf", 0),
                        ("Times New Roman Italic.ttf", 0),
                        ("DejaVuSerif-Italic.ttf", 0),
                        ("latin_serif_italic.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSerif-Italic.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/dejavu/DejaVuSerif-Italic.ttf", 0),
                        ("/usr/share/fonts/truetype/freefont/FreeSerifItalic.ttf", 0),
                        (
                            "/System/Library/Fonts/Supplemental/Times New Roman Italic.ttf",
                            0,
                        ),
                        ("/System/Library/Fonts/Times.ttc", 2),
                        ("C:\\Windows\\Fonts\\timesi.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub(crate) fn latin_serif_bold_italic(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_serif_bold_italic
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSerif-BoldItalic.ttf", 0),
                        ("Times New Roman Bold Italic.ttf", 0),
                        ("DejaVuSerif-BoldItalic.ttf", 0),
                        ("latin_serif_bold_italic.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSerif-BoldItalic.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/dejavu/DejaVuSerif-BoldItalic.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/freefont/FreeSerifBoldItalic.ttf",
                            0,
                        ),
                        (
                            "/System/Library/Fonts/Supplemental/Times New Roman Bold Italic.ttf",
                            0,
                        ),
                        ("/System/Library/Fonts/Times.ttc", 3),
                        ("C:\\Windows\\Fonts\\timesbi.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn latin_sans_regular(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_sans_regular
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSans-Regular.ttf", 0),
                        ("Arial.ttf", 0),
                        ("DejaVuSans.ttf", 0),
                        ("latin_sans_regular.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf", 0),
                        ("/usr/share/fonts/truetype/freefont/FreeSans.ttf", 0),
                        ("/System/Library/Fonts/Supplemental/Arial.ttf", 0),
                        ("/System/Library/Fonts/Helvetica.ttc", 0),
                        ("C:\\Windows\\Fonts\\arial.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn latin_sans_bold(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_sans_bold
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSans-Bold.ttf", 0),
                        ("Arial Bold.ttf", 0),
                        ("DejaVuSans-Bold.ttf", 0),
                        ("latin_sans_bold.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf", 0),
                        ("/usr/share/fonts/truetype/freefont/FreeSansBold.ttf", 0),
                        ("/System/Library/Fonts/Supplemental/Arial Bold.ttf", 0),
                        ("/System/Library/Fonts/Helvetica.ttc", 1),
                        ("C:\\Windows\\Fonts\\arialbd.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub(crate) fn latin_sans_italic(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_sans_italic
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSans-Italic.ttf", 0),
                        ("Arial Italic.ttf", 0),
                        ("DejaVuSans-Oblique.ttf", 0),
                        ("latin_sans_italic.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSans-Italic.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/dejavu/DejaVuSans-Oblique.ttf", 0),
                        ("/usr/share/fonts/truetype/freefont/FreeSansOblique.ttf", 0),
                        ("/System/Library/Fonts/Supplemental/Arial Italic.ttf", 0),
                        ("/System/Library/Fonts/Helvetica.ttc", 2),
                        ("C:\\Windows\\Fonts\\ariali.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub(crate) fn latin_sans_bold_italic(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .latin_sans_bold_italic
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationSans-BoldItalic.ttf", 0),
                        ("Arial Bold Italic.ttf", 0),
                        ("DejaVuSans-BoldOblique.ttf", 0),
                        ("latin_sans_bold_italic.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationSans-BoldItalic.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/dejavu/DejaVuSans-BoldOblique.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/freefont/FreeSansBoldOblique.ttf",
                            0,
                        ),
                        (
                            "/System/Library/Fonts/Supplemental/Arial Bold Italic.ttf",
                            0,
                        ),
                        ("/System/Library/Fonts/Helvetica.ttc", 3),
                        ("C:\\Windows\\Fonts\\arialbi.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn mono_regular(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .mono_regular
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationMono-Regular.ttf", 0),
                        ("Courier New.ttf", 0),
                        ("DejaVuSansMono.ttf", 0),
                        ("D2Coding.ttf", 0),
                        ("mono_regular.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationMono-Regular.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf", 0),
                        ("/usr/share/fonts/truetype/freefont/FreeMono.ttf", 0),
                        ("/System/Library/Fonts/Supplemental/Courier New.ttf", 0),
                        ("/System/Library/Fonts/Menlo.ttc", 0),
                        ("C:\\Windows\\Fonts\\consola.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub fn mono_bold(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .mono_bold
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationMono-Bold.ttf", 0),
                        ("Courier New Bold.ttf", 0),
                        ("DejaVuSansMono-Bold.ttf", 0),
                        ("D2CodingBold.ttf", 0),
                        ("mono_bold.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationMono-Bold.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Bold.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/freefont/FreeMonoBold.ttf", 0),
                        ("/System/Library/Fonts/Supplemental/Courier New Bold.ttf", 0),
                        ("/System/Library/Fonts/Menlo.ttc", 1),
                        ("C:\\Windows\\Fonts\\consolab.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub(crate) fn mono_italic(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .mono_italic
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationMono-Italic.ttf", 0),
                        ("Courier New Italic.ttf", 0),
                        ("DejaVuSansMono-Oblique.ttf", 0),
                        ("mono_italic.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationMono-Italic.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-Oblique.ttf",
                            0,
                        ),
                        ("/usr/share/fonts/truetype/freefont/FreeMonoOblique.ttf", 0),
                        (
                            "/System/Library/Fonts/Supplemental/Courier New Italic.ttf",
                            0,
                        ),
                        ("/System/Library/Fonts/Menlo.ttc", 2),
                        ("C:\\Windows\\Fonts\\consolai.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    #[inline]
    pub(crate) fn mono_bold_italic(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .mono_bold_italic
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("LiberationMono-BoldItalic.ttf", 0),
                        ("Courier New Bold Italic.ttf", 0),
                        ("DejaVuSansMono-BoldOblique.ttf", 0),
                        ("mono_bold_italic.ttf", 0),
                    ],
                    &[
                        (
                            "/usr/share/fonts/truetype/liberation/LiberationMono-BoldItalic.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/dejavu/DejaVuSansMono-BoldOblique.ttf",
                            0,
                        ),
                        (
                            "/usr/share/fonts/truetype/freefont/FreeMonoBoldOblique.ttf",
                            0,
                        ),
                        (
                            "/System/Library/Fonts/Supplemental/Courier New Bold Italic.ttf",
                            0,
                        ),
                        ("/System/Library/Fonts/Menlo.ttc", 3),
                        ("C:\\Windows\\Fonts\\consolaz.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    /// Broad-coverage BMP/Old-Hangul/CJK fallback face (e.g. GNU Unifont), loaded lazily only on glyph miss.
    #[inline]
    pub fn unicode_fallback(&self) -> Option<&'static SystemFaceSlot> {
        SYSTEM_CATALOG
            .unicode_fallback
            .get_or_init(|| {
                load_first_slot_with_override(
                    &[
                        ("unifont.otf", 0),
                        ("unifont.ttf", 0),
                        ("Arial Unicode.ttf", 0),
                        ("unicode_fallback.ttf", 0),
                    ],
                    &[
                        ("/usr/share/fonts/opentype/unifont/unifont.otf", 0),
                        ("/usr/share/fonts/opentype/unifont/unifont_csur.otf", 0),
                        ("/System/Library/Fonts/Supplemental/Arial Unicode.ttf", 0),
                        ("/System/Library/Fonts/Apple Symbols.ttf", 0),
                        ("/System/Library/Fonts/AppleSDGothicNeo.ttc", 0),
                        ("C:\\Windows\\Fonts\\seguisym.ttf", 0),
                    ],
                )
            })
            .as_ref()
    }

    /// Count how many font slots have actually been initialized so far (useful for lazy-loading diagnostics).
    pub fn initialized_slot_count(&self) -> usize {
        [
            self.cjk_serif_regular.get().is_some(),
            self.cjk_serif_bold.get().is_some(),
            self.cjk_sans_regular.get().is_some(),
            self.cjk_sans_bold.get().is_some(),
            self.latin_serif_regular.get().is_some(),
            self.latin_serif_bold.get().is_some(),
            self.latin_serif_italic.get().is_some(),
            self.latin_serif_bold_italic.get().is_some(),
            self.latin_sans_regular.get().is_some(),
            self.latin_sans_bold.get().is_some(),
            self.latin_sans_italic.get().is_some(),
            self.latin_sans_bold_italic.get().is_some(),
            self.mono_regular.get().is_some(),
            self.mono_bold.get().is_some(),
            self.mono_italic.get().is_some(),
            self.mono_bold_italic.get().is_some(),
            self.unicode_fallback.get().is_some(),
        ]
        .into_iter()
        .filter(|&b| b)
        .count()
    }
}

/// Access the process-wide lazy system font catalog.
#[inline(always)]
pub fn system_catalog() -> &'static SystemFontCatalog {
    &SYSTEM_CATALOG
}

/// Deterministically resolved font descriptor including canonical Hancom alias,
/// system font path (if installed), and exact OpenType baseline/ascender metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFontFace {
    pub requested_name: String,
    pub canonical_alias: &'static str,
    pub category: FontCategory,
    pub css_stack: &'static str,
    pub system_path: Option<&'static str>,
    pub face_index: u32,
    pub bold: bool,
    pub metrics: OpenTypeFontMetrics,
}

/// Host-injected OpenType/TrueType font face entry stored inside [`SharedFontDb`].
#[derive(Debug, Clone)]
pub struct HostFontEntry {
    pub family: String,
    pub category: FontCategory,
    pub bold: bool,
    pub italic: bool,
    pub face_index: u32,
    pub metrics: OpenTypeFontMetrics,
    pub bytes: Arc<Vec<u8>>,
}

#[derive(Debug, Default)]
struct HostFontRegistry {
    by_family: HashMap<(String, bool, bool), HostFontEntry>,
    by_category: HashMap<(FontCategory, bool, bool), HostFontEntry>,
}

/// Thread-safe, host-injected font database (`Send + Sync`) allowing embedded desktop or
/// WebAssembly hosts to supply OpenType/TrueType font bytes directly with zero disk probing.
#[derive(Debug, Clone, Default)]
pub struct SharedFontDb {
    inner: Arc<RwLock<HostFontRegistry>>,
}

impl SharedFontDb {
    /// Creates an empty host font database.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates and registers raw TrueType/OpenType font bytes (`face_index = 0`) under
    /// `family` (and its classified [`FontCategory`] as fallback if not yet occupied).
    pub fn register_font_bytes(
        &self,
        family: impl Into<String>,
        bold: bool,
        italic: bool,
        bytes: Vec<u8>,
    ) -> Result<OpenTypeFontMetrics> {
        self.register_font_collection_bytes(family, bold, italic, bytes, 0)
    }

    /// Validates and registers raw TrueType/OpenType/TTC font bytes at `face_index`.
    pub fn register_font_collection_bytes(
        &self,
        family: impl Into<String>,
        bold: bool,
        italic: bool,
        bytes: Vec<u8>,
        face_index: u32,
    ) -> Result<OpenTypeFontMetrics> {
        if bytes.is_empty() || bytes.len() as u64 > MAX_OVERRIDE_FONT_BYTES {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Host font byte length ({}) must be in 1..={MAX_OVERRIDE_FONT_BYTES}",
                bytes.len()
            )));
        }
        let face = Face::parse(&bytes, face_index).map_err(|e| {
            Hwp2xError::InvalidFormat(format!(
                "Invalid OpenType/TrueType host font bytes (face_index={face_index}): {e}"
            ))
        })?;
        let metrics = OpenTypeFontMetrics::from_face(&face);
        let family_str = family.into();
        let (_, category, _) = classify_hancom_alias(&family_str);
        let entry = HostFontEntry {
            family: family_str.clone(),
            category,
            bold,
            italic,
            face_index,
            metrics,
            bytes: Arc::new(bytes),
        };
        let key = normalize_font_key(&family_str);
        let mut reg = self.inner.write().unwrap_or_else(|e| e.into_inner());
        reg.by_family.insert((key, bold, italic), entry.clone());
        reg.by_category
            .entry((category, bold, italic))
            .or_insert(entry);
        Ok(metrics)
    }

    /// Validates and registers raw font bytes directly for a [`FontCategory`] slot.
    pub fn register_category_bytes(
        &self,
        category: FontCategory,
        bold: bool,
        italic: bool,
        bytes: Vec<u8>,
        face_index: u32,
    ) -> Result<OpenTypeFontMetrics> {
        if bytes.is_empty() || bytes.len() as u64 > MAX_OVERRIDE_FONT_BYTES {
            return Err(Hwp2xError::InvalidFormat(format!(
                "Host font byte length ({}) must be in 1..={MAX_OVERRIDE_FONT_BYTES}",
                bytes.len()
            )));
        }
        let face = Face::parse(&bytes, face_index).map_err(|e| {
            Hwp2xError::InvalidFormat(format!(
                "Invalid OpenType/TrueType host font bytes (face_index={face_index}): {e}"
            ))
        })?;
        let metrics = OpenTypeFontMetrics::from_face(&face);
        let entry = HostFontEntry {
            family: format!("{category:?}"),
            category,
            bold,
            italic,
            face_index,
            metrics,
            bytes: Arc::new(bytes),
        };
        let mut reg = self.inner.write().unwrap_or_else(|e| e.into_inner());
        reg.by_category.insert((category, bold, italic), entry);
        Ok(metrics)
    }

    /// Look up a registered host font by family name (exact style, then regular fallback).
    pub fn lookup_family(&self, family: &str, bold: bool, italic: bool) -> Option<HostFontEntry> {
        let key = normalize_font_key(family);
        let reg = self.inner.read().unwrap_or_else(|e| e.into_inner());
        reg.by_family
            .get(&(key.clone(), bold, italic))
            .or_else(|| reg.by_family.get(&(key.clone(), bold, false)))
            .or_else(|| reg.by_family.get(&(key, false, false)))
            .cloned()
    }

    /// Look up a registered host font by [`FontCategory`] (exact style, then regular fallback).
    pub fn lookup_category(
        &self,
        category: FontCategory,
        bold: bool,
        italic: bool,
    ) -> Option<HostFontEntry> {
        let reg = self.inner.read().unwrap_or_else(|e| e.into_inner());
        reg.by_category
            .get(&(category, bold, italic))
            .or_else(|| reg.by_category.get(&(category, bold, false)))
            .or_else(|| reg.by_category.get(&(category, false, false)))
            .cloned()
    }

    /// Returns the number of registered host font family entries.
    pub fn font_count(&self) -> usize {
        let reg = self.inner.read().unwrap_or_else(|e| e.into_inner());
        reg.by_family.len().max(reg.by_category.len())
    }

    /// Returns `true` when no host font bytes have been registered.
    pub fn is_empty(&self) -> bool {
        let reg = self.inner.read().unwrap_or_else(|e| e.into_inner());
        reg.by_family.is_empty() && reg.by_category.is_empty()
    }
}

/// Explicit font resolution environment mapping proprietary Hancom/Windows Korean & Latin
/// font names deterministically to host-injected or installed OpenType/TrueType faces and metrics.
#[derive(Debug, Clone, Default)]
pub struct FontEnvironment {
    /// Custom per-session substitution rules (lowercased requested name -> target alias).
    substitutions: HashMap<String, String>,
    /// When `true`, preserve source typographic metrics where known.
    pub preserve_source_metrics: bool,
    /// Optional thread-safe host-injected font database (`Send + Sync`).
    host_fonts: Option<SharedFontDb>,
    /// When `true`, disables all filesystem/system font probing (deterministic isolated mode).
    isolated_mode: bool,
}

impl FontEnvironment {
    pub fn new() -> Self {
        Self {
            substitutions: HashMap::new(),
            preserve_source_metrics: true,
            host_fonts: None,
            isolated_mode: false,
        }
    }

    /// Creates an isolated [`FontEnvironment`] backed by an empty [`SharedFontDb`] that never
    /// probes the host filesystem or system font directories.
    pub fn isolated() -> Self {
        Self {
            substitutions: HashMap::new(),
            preserve_source_metrics: true,
            host_fonts: Some(SharedFontDb::new()),
            isolated_mode: true,
        }
    }

    /// Attaches a shared host font database (`Send + Sync`) to this environment.
    pub fn with_shared_font_db(mut self, db: SharedFontDb) -> Self {
        self.host_fonts = Some(db);
        self
    }

    /// Enables or disables isolated mode (when `true`, zero disk probing occurs).
    pub fn with_isolated_mode(mut self, isolated: bool) -> Self {
        self.isolated_mode = isolated;
        self
    }

    /// Mutably sets isolated mode (zero disk probing when `true`).
    pub fn set_isolated_mode(&mut self, isolated: bool) {
        self.isolated_mode = isolated;
    }

    /// Returns `true` when filesystem/system font probing is disabled.
    pub fn is_isolated(&self) -> bool {
        self.isolated_mode
    }

    /// Returns a reference to the attached [`SharedFontDb`], if any.
    pub fn shared_font_db(&self) -> Option<&SharedFontDb> {
        self.host_fonts.as_ref()
    }

    /// Registers raw OpenType/TrueType font bytes into this environment's [`SharedFontDb`]
    /// (creating one on demand if not yet attached).
    pub fn register_host_font_bytes(
        &mut self,
        family: impl Into<String>,
        bold: bool,
        italic: bool,
        bytes: Vec<u8>,
    ) -> Result<OpenTypeFontMetrics> {
        let db = self.host_fonts.get_or_insert_with(SharedFontDb::new);
        db.register_font_bytes(family, bold, italic, bytes)
    }

    /// Resolves raw OpenType/TrueType bytes `(bytes, face_index, metrics)` for `(font_name, bold, italic)`
    /// from host-injected fonts first, falling back to system fonts only when `!self.isolated_mode`.
    pub fn resolve_font_bytes(
        &self,
        font_name: &str,
        bold: bool,
        italic: bool,
    ) -> Option<(Arc<Vec<u8>>, u32, OpenTypeFontMetrics)> {
        let effective = self.effective_font_name(font_name);
        let (_, category, _) = classify_hancom_alias(effective);
        if let Some(ref db) = self.host_fonts
            && let Some(entry) = db
                .lookup_family(effective, bold, italic)
                .or_else(|| db.lookup_family(font_name, bold, italic))
                .or_else(|| db.lookup_category(category, bold, italic))
        {
            return Some((Arc::clone(&entry.bytes), entry.face_index, entry.metrics));
        }
        if self.isolated_mode {
            return None;
        }
        let (slot_opt, _) = select_system_slot_styled(category, bold, italic);
        slot_opt.map(|s| (Arc::new(s.data.to_vec()), s.face_index, s.metrics))
    }

    fn effective_font_name<'a>(&'a self, font_name: &'a str) -> &'a str {
        if self.substitutions.is_empty() {
            font_name
        } else {
            let key = normalize_font_key(font_name);
            self.substitutions
                .get(&key)
                .map(String::as_str)
                .unwrap_or(font_name)
        }
    }

    fn lookup_host_entry(
        &self,
        font_name: &str,
        category: FontCategory,
        bold: bool,
    ) -> Option<HostFontEntry> {
        let db = self.host_fonts.as_ref()?;
        let effective = self.effective_font_name(font_name);
        db.lookup_family(effective, bold, false)
            .or_else(|| db.lookup_family(font_name, bold, false))
            .or_else(|| db.lookup_category(category, bold, false))
    }

    /// Return the shared default system `FontEnvironment`.
    #[inline]
    pub fn default_system() -> &'static Self {
        static DEFAULT_ENV: OnceLock<FontEnvironment> = OnceLock::new();
        DEFAULT_ENV.get_or_init(FontEnvironment::new)
    }

    /// Register an explicit font name substitution (e.g. `"CustomCorpFont"` -> `"함초롬돋움"`).
    pub fn add_substitution(&mut self, from: impl Into<String>, to: impl Into<String>) {
        self.substitutions
            .insert(normalize_font_key(&from.into()), to.into());
    }

    /// Zero-allocation fast lookup of `OpenTypeFontMetrics` for `(font_name, bold)`.
    #[inline]
    pub fn metrics_for(&self, font_name: &str, bold: bool) -> OpenTypeFontMetrics {
        let effective = self.effective_font_name(font_name);
        let (_, category, _) = classify_hancom_alias(effective);
        if let Some(entry) = self.lookup_host_entry(font_name, category, bold) {
            return entry.metrics;
        }
        if self.isolated_mode {
            return OpenTypeFontMetrics::fallback_for(category);
        }
        *METRICS_CACHE[category.cache_index(bold)].get_or_init(|| {
            select_system_slot(category, bold)
                .map(|s| s.metrics)
                .unwrap_or_else(|| OpenTypeFontMetrics::fallback_for(category))
        })
    }

    /// Resolve a Hancom/Korean/Latin/CSS font name deterministically to a host-injected or
    /// installed system face and its exact OpenType metrics.
    pub fn resolve(&self, font_name: &str, bold: bool) -> ResolvedFontFace {
        let effective = self.effective_font_name(font_name);
        let (canonical_alias, category, css_stack) = classify_hancom_alias(effective);
        if let Some(entry) = self.lookup_host_entry(font_name, category, bold) {
            return ResolvedFontFace {
                requested_name: font_name.to_string(),
                canonical_alias,
                category,
                css_stack,
                system_path: None,
                face_index: entry.face_index,
                bold,
                metrics: entry.metrics,
            };
        }
        let (system_path, face_index, metrics) = if self.isolated_mode {
            (None, 0, OpenTypeFontMetrics::fallback_for(category))
        } else {
            match select_system_slot(category, bold) {
                Some(s) => (Some(s.path), s.face_index, s.metrics),
                None => (None, 0, OpenTypeFontMetrics::fallback_for(category)),
            }
        };

        ResolvedFontFace {
            requested_name: font_name.to_string(),
            canonical_alias,
            category,
            css_stack,
            system_path,
            face_index,
            bold,
            metrics,
        }
    }

    /// Return the exact baseline offset from line-box top in CSS px for `font_name` at `font_size_px`
    /// with zero heap allocations in the common (default environment) layout hot path.
    #[inline]
    pub fn baseline_offset_px(&self, font_name: &str, font_size_px: f64, bold: bool) -> f64 {
        self.metrics_for(font_name, bold)
            .baseline_offset_px(font_size_px)
    }

    /// Return the loaded `SystemFaceSlot` for `(font_name, bold)` if available (always `None` in isolated mode).
    pub fn face_slot(&self, font_name: &str, bold: bool) -> Option<&'static SystemFaceSlot> {
        if self.isolated_mode {
            return None;
        }
        let effective = self.effective_font_name(font_name);
        let (_, category, _) = classify_hancom_alias(effective);
        select_system_slot(category, bold)
    }

    /// Resolve a font name for a specific Hancom `ScriptGroup` slot, applying script-appropriate
    /// default category fallback when the requested name is empty or generic.
    pub fn resolve_for_script(
        &self,
        font_name: &str,
        script: crate::model::ScriptGroup,
        bold: bool,
    ) -> ResolvedFontFace {
        let trimmed = font_name.trim();
        if trimmed.is_empty() {
            let default_name = default_font_name_for_script(script);
            return self.resolve(default_name, bold);
        }
        let mut resolved = self.resolve(trimmed, bold);
        // If an unrecognized font name defaulted to CjkSerif for a Latin/Other/Symbol script,
        // select a script-appropriate category when the requested name has no CJK hint.
        if resolved.requested_name.trim() != resolved.canonical_alias
            && !contains_cjk_or_hancom_hint(trimmed)
        {
            match script {
                crate::model::ScriptGroup::Latin | crate::model::ScriptGroup::Other => {
                    if matches!(resolved.category, FontCategory::CjkSerif) {
                        resolved.category = FontCategory::LatinSerif;
                        if let Some(entry) = self
                            .host_fonts
                            .as_ref()
                            .and_then(|db| db.lookup_category(resolved.category, bold, false))
                        {
                            resolved.system_path = None;
                            resolved.face_index = entry.face_index;
                            resolved.metrics = entry.metrics;
                        } else if self.isolated_mode {
                            resolved.system_path = None;
                            resolved.metrics = OpenTypeFontMetrics::fallback_for(resolved.category);
                        } else if let Some(slot) = select_system_slot(resolved.category, bold) {
                            resolved.system_path = Some(slot.path);
                            resolved.face_index = slot.face_index;
                            resolved.metrics = slot.metrics;
                        } else {
                            resolved.metrics = OpenTypeFontMetrics::fallback_for(resolved.category);
                        }
                    }
                }
                _ => {}
            }
        }
        resolved
    }

    /// Resolve a document `FontFace` following the deterministic fallback chain:
    /// (a) document-declared `subst_font` / `alternate`, (b) primary `name` via Hancom alias table,
    /// (c) script-matched system fallback font.
    pub fn resolve_face_for_script(
        &self,
        face: &crate::model::FontFace,
        script: crate::model::ScriptGroup,
        bold: bool,
    ) -> ResolvedFontFace {
        let primary = self.resolve_for_script(&face.name, script, bold);
        if primary.system_path.is_some() {
            return primary;
        }
        if let Some(ref subst) = face.subst_font
            && !subst.face.trim().is_empty()
        {
            let sub_res = self.resolve_for_script(&subst.face, script, bold);
            if sub_res.system_path.is_some() {
                return sub_res;
            }
        }
        if let Some(ref alt) = face.alternate
            && !alt.trim().is_empty()
        {
            let alt_res = self.resolve_for_script(alt, script, bold);
            if alt_res.system_path.is_some() {
                return alt_res;
            }
        }
        primary
    }

    /// Determine whether synthetic bold dilation or synthetic italic horizontal shear
    /// is required because no native bold/italic system face is loaded for `(category, bold, italic)`.
    pub fn synthetic_style(
        &self,
        category: FontCategory,
        bold: bool,
        italic: bool,
    ) -> SyntheticFontStyle {
        let has_native_bold = if bold {
            if let Some(ref db) = self.host_fonts
                && db.lookup_category(category, true, false).is_some()
            {
                true
            } else if self.isolated_mode {
                false
            } else {
                let reg = select_system_slot(category, false).map(|s| (s.path, s.face_index));
                let bld = select_system_slot(category, true).map(|s| (s.path, s.face_index));
                bld.is_some() && bld != reg
            }
        } else {
            true
        };
        SyntheticFontStyle {
            synthetic_bold: bold && !has_native_bold,
            synthetic_italic: italic,
            italic_shear_deg: if italic { 12.0 } else { 0.0 },
        }
    }
}

/// Synthetic bold/italic fallback instructions when a native font variant is unavailable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyntheticFontStyle {
    /// Emit stroke dilation / multi-pass offset when native bold face is absent.
    pub synthetic_bold: bool,
    /// Apply horizontal baseline shear when native italic face is absent.
    pub synthetic_italic: bool,
    /// Horizontal shear angle in degrees (typically 12.0°).
    pub italic_shear_deg: f64,
}

/// Default canonical font family name for each of Hancom's 7 script slots.
pub const fn default_font_name_for_script(script: crate::model::ScriptGroup) -> &'static str {
    match script {
        crate::model::ScriptGroup::Hangul
        | crate::model::ScriptGroup::Hanja
        | crate::model::ScriptGroup::Japanese
        | crate::model::ScriptGroup::Symbol
        | crate::model::ScriptGroup::User => "함초롬바탕",
        crate::model::ScriptGroup::Latin | crate::model::ScriptGroup::Other => "Times New Roman",
    }
}

fn contains_cjk_or_hancom_hint(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    name.chars().any(|c| (c as u32) >= 0x1100)
        || lower.contains("batang")
        || lower.contains("dotum")
        || lower.contains("gulim")
        || lower.contains("malgun")
        || lower.contains("myeongjo")
        || lower.contains("myungjo")
        || lower.contains("gungsuh")
        || lower.contains("gothic")
        || lower.contains("noto")
        || lower.contains("nanum")
        || lower.contains("hcr")
        || lower.contains("cjk")
}

fn normalize_font_key(name: &str) -> String {
    let primary = name.split(',').next().unwrap_or(name);
    primary
        .trim()
        .trim_matches(|c| c == '\'' || c == '"')
        .to_lowercase()
}

/// Normalize primary CSS/HWP font name into a stack buffer (ASCII-lowercased, spaces stripped)
/// without heap allocation for typical font names (`<= 128` UTF-8 bytes).
#[inline]
fn compact_primary_into<'a>(name: &str, buf: &'a mut [u8; 128]) -> Option<&'a str> {
    let primary = name
        .split(',')
        .next()
        .unwrap_or(name)
        .trim()
        .trim_matches(|c| c == '\'' || c == '"');
    let mut len = 0usize;
    for ch in primary.chars() {
        if ch.is_whitespace() {
            continue;
        }
        if ch.is_ascii() {
            if len >= buf.len() {
                return None;
            }
            buf[len] = (ch as u8).to_ascii_lowercase();
            len += 1;
        } else {
            let mut enc = [0u8; 4];
            let s = ch.encode_utf8(&mut enc);
            if len + s.len() > buf.len() {
                return None;
            }
            buf[len..len + s.len()].copy_from_slice(s.as_bytes());
            len += s.len();
        }
    }
    std::str::from_utf8(&buf[..len]).ok()
}

/// Deterministically map Hancom Korean & standard Latin font aliases to
/// `(canonical_alias, FontCategory, css_stack)` with zero heap allocations on hot paths.
#[inline]
pub fn classify_hancom_alias(name: &str) -> (&'static str, FontCategory, &'static str) {
    // Ultra-fast exact match on common canonical Hancom / Windows font names (0 allocations)
    match name.trim() {
        "함초롬바탕" | "HCR Batang" | "함초롬바탕 확장" | "함초롬바탕 확장B" => {
            return (
                "함초롬바탕",
                FontCategory::CjkSerif,
                "'Noto Serif KR', 'NanumMyeongjo', 'HCR Batang', serif",
            );
        }
        "함초롬돋움" | "HCR Dotum" | "함초롬돋움 확장" => {
            return (
                "함초롬돋움",
                FontCategory::CjkSans,
                "'Noto Sans KR', 'NanumGothic', 'HCR Dotum', sans-serif",
            );
        }
        "맑은 고딕" | "Malgun Gothic" => {
            return (
                "맑은 고딕",
                FontCategory::CjkSans,
                "'Noto Sans KR', 'Malgun Gothic', sans-serif",
            );
        }
        "바탕" | "바탕체" | "Batang" => {
            return (
                "바탕",
                FontCategory::CjkSerif,
                "'Noto Serif KR', 'NanumMyeongjo', 'Batang', serif",
            );
        }
        "돋움" | "돋움체" | "Dotum" => {
            return (
                "돋움",
                FontCategory::CjkSans,
                "'Noto Sans KR', 'Dotum', sans-serif",
            );
        }
        "굴림" | "굴림체" | "Gulim" => {
            return (
                "굴림",
                FontCategory::CjkSans,
                "'Noto Sans KR', 'Gulim', sans-serif",
            );
        }
        "휴먼명조" => {
            return (
                "휴먼명조",
                FontCategory::CjkSerif,
                "'Noto Serif KR', 'NanumMyeongjo', serif",
            );
        }
        "신명조" | "HY신명조" => {
            return (
                "신명조",
                FontCategory::CjkSerif,
                "'Noto Serif KR', 'NanumMyeongjo', serif",
            );
        }
        "궁서" | "궁서체" | "Gungsuh" => {
            return (
                "궁서",
                FontCategory::CjkSerif,
                "'Noto Serif KR', 'Gungsuh', serif",
            );
        }
        "D2Coding" => {
            return (
                "D2Coding",
                FontCategory::Monospace,
                "'D2Coding', 'Liberation Mono', 'DejaVu Sans Mono', monospace",
            );
        }
        "Times New Roman" => {
            return (
                "Times New Roman",
                FontCategory::LatinSerif,
                "'Liberation Serif', 'Times New Roman', serif",
            );
        }
        "Arial" | "Helvetica" => {
            return (
                "Arial",
                FontCategory::LatinSans,
                "'Liberation Sans', 'Arial', sans-serif",
            );
        }
        _ => {}
    }

    let mut stack_buf = [0u8; 128];
    let owned_fallback: String;
    let compact: &str = match compact_primary_into(name, &mut stack_buf) {
        Some(s) => s,
        None => {
            owned_fallback = normalize_font_key(name)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            &owned_fallback
        }
    };

    if compact.contains("함초롬바탕") || compact.contains("hcrbatang") || compact == "batang" {
        return (
            "함초롬바탕",
            FontCategory::CjkSerif,
            "'Noto Serif KR', 'NanumMyeongjo', 'HCR Batang', serif",
        );
    }
    if compact.contains("함초롬돋움") || compact.contains("hcrdotum") {
        return (
            "함초롬돋움",
            FontCategory::CjkSans,
            "'Noto Sans KR', 'NanumGothic', 'HCR Dotum', sans-serif",
        );
    }
    if compact.contains("맑은고딕")
        || compact.contains("malgungothic")
        || compact.contains("malgun")
    {
        return (
            "맑은 고딕",
            FontCategory::CjkSans,
            "'Noto Sans KR', 'Malgun Gothic', sans-serif",
        );
    }
    if compact.contains("휴먼명조") || compact.contains("humanmyeongjo") {
        return (
            "휴먼명조",
            FontCategory::CjkSerif,
            "'Noto Serif KR', 'NanumMyeongjo', serif",
        );
    }
    if compact.contains("신명조") || compact.contains("shinmyeongjo") || compact.contains("신명")
    {
        return (
            "신명조",
            FontCategory::CjkSerif,
            "'Noto Serif KR', 'NanumMyeongjo', serif",
        );
    }
    if compact.contains("궁서") || compact.contains("gungsuh") || compact.contains("gungseo") {
        return (
            "궁서",
            FontCategory::CjkSerif,
            "'Noto Serif KR', 'Gungsuh', serif",
        );
    }
    if compact.contains("바탕")
        || compact.contains("batang")
        || compact.contains("명조")
        || compact.contains("myeongjo")
        || compact.contains("myungjo")
    {
        return (
            "바탕",
            FontCategory::CjkSerif,
            "'Noto Serif KR', 'NanumMyeongjo', 'Batang', serif",
        );
    }
    if compact.contains("돋움") || compact.contains("dotum") {
        return (
            "돋움",
            FontCategory::CjkSans,
            "'Noto Sans KR', 'Dotum', sans-serif",
        );
    }
    if compact.contains("굴림") || compact.contains("gulim") {
        return (
            "굴림",
            FontCategory::CjkSans,
            "'Noto Sans KR', 'Gulim', sans-serif",
        );
    }
    if compact.contains("d2coding") {
        return (
            "D2Coding",
            FontCategory::Monospace,
            "'D2Coding', 'Liberation Mono', 'DejaVu Sans Mono', monospace",
        );
    }
    if compact.contains("timesnewroman") || compact == "times" {
        return (
            "Times New Roman",
            FontCategory::LatinSerif,
            "'Liberation Serif', 'Times New Roman', serif",
        );
    }
    if compact.contains("arial") || compact.contains("helvetica") {
        return (
            "Arial",
            FontCategory::LatinSans,
            "'Liberation Sans', 'Arial', sans-serif",
        );
    }

    // Generic / CSS stack fallbacks
    if compact.contains("mono")
        || compact.contains("consolas")
        || compact.contains("courier")
        || compact.contains("coding")
    {
        (
            "D2Coding",
            FontCategory::Monospace,
            "'D2Coding', 'Liberation Mono', monospace",
        )
    } else if compact.contains("notoserif") || compact.contains("nanummyeongjo") {
        (
            "함초롬바탕",
            FontCategory::CjkSerif,
            "'Noto Serif KR', 'NanumMyeongjo', serif",
        )
    } else if compact.contains("notosans")
        || compact.contains("nanumgothic")
        || compact.contains("고딕")
        || compact.contains("gothic")
    {
        (
            "함초롬돋움",
            FontCategory::CjkSans,
            "'Noto Sans KR', 'NanumGothic', sans-serif",
        )
    } else if compact.contains("serif")
        && !compact.contains("sans-serif")
        && !compact.contains("sansserif")
    {
        (
            "Times New Roman",
            FontCategory::LatinSerif,
            "'Liberation Serif', 'DejaVu Serif', serif",
        )
    } else if compact.contains("sans") {
        (
            "Arial",
            FontCategory::LatinSans,
            "'Liberation Sans', 'DejaVu Sans', sans-serif",
        )
    } else {
        (
            "함초롬바탕",
            FontCategory::CjkSerif,
            "'Noto Serif KR', 'Noto Sans KR', serif",
        )
    }
}

/// Select the best installed system font slot for `(category, bold)` lazily and deterministically.
pub fn select_system_slot(category: FontCategory, bold: bool) -> Option<&'static SystemFaceSlot> {
    let cat = system_catalog();
    match (category, bold) {
        (FontCategory::CjkSerif, false) => cat
            .cjk_serif_regular()
            .or_else(|| cat.cjk_sans_regular())
            .or_else(|| cat.latin_serif_regular()),
        (FontCategory::CjkSerif, true) => cat
            .cjk_serif_bold()
            .or_else(|| cat.cjk_serif_regular())
            .or_else(|| cat.cjk_sans_bold()),
        (FontCategory::CjkSans, false) => cat
            .cjk_sans_regular()
            .or_else(|| cat.cjk_serif_regular())
            .or_else(|| cat.latin_sans_regular()),
        (FontCategory::CjkSans, true) => cat
            .cjk_sans_bold()
            .or_else(|| cat.cjk_sans_regular())
            .or_else(|| cat.latin_sans_bold()),
        (FontCategory::LatinSerif, false) => cat
            .latin_serif_regular()
            .or_else(|| cat.latin_sans_regular())
            .or_else(|| cat.cjk_serif_regular()),
        (FontCategory::LatinSerif, true) => cat
            .latin_serif_bold()
            .or_else(|| cat.latin_serif_regular())
            .or_else(|| cat.latin_sans_bold()),
        (FontCategory::LatinSans, false) => {
            cat.latin_sans_regular().or_else(|| cat.cjk_sans_regular())
        }
        (FontCategory::LatinSans, true) => cat
            .latin_sans_bold()
            .or_else(|| cat.latin_sans_regular())
            .or_else(|| cat.cjk_sans_bold()),
        (FontCategory::Monospace, false) => cat.mono_regular().or_else(|| cat.latin_sans_regular()),
        (FontCategory::Monospace, true) => cat
            .mono_bold()
            .or_else(|| cat.mono_regular())
            .or_else(|| cat.latin_sans_bold()),
    }
}

/// Select the best installed system font slot for `(category, bold, italic)`, returning
/// `(slot, needs_synthetic_italic)`. When `italic` is true and a native italic face is
/// available for the category, `needs_synthetic_italic` is `false`; otherwise callers
/// should apply a deterministic horizontal shear around the baseline.
pub(crate) fn select_system_slot_styled(
    category: FontCategory,
    bold: bool,
    italic: bool,
) -> (Option<&'static SystemFaceSlot>, bool) {
    if !italic {
        return (select_system_slot(category, bold), false);
    }
    let cat = system_catalog();
    let native_italic = match (category, bold) {
        (FontCategory::LatinSerif, false) => cat.latin_serif_italic(),
        (FontCategory::LatinSerif, true) => cat
            .latin_serif_bold_italic()
            .or_else(|| cat.latin_serif_italic()),
        (FontCategory::LatinSans, false) => cat.latin_sans_italic(),
        (FontCategory::LatinSans, true) => cat
            .latin_sans_bold_italic()
            .or_else(|| cat.latin_sans_italic()),
        (FontCategory::Monospace, false) => cat.mono_italic(),
        (FontCategory::Monospace, true) => cat.mono_bold_italic().or_else(|| cat.mono_italic()),
        (FontCategory::CjkSerif | FontCategory::CjkSans, _) => None,
    };
    if let Some(slot) = native_italic {
        (Some(slot), false)
    } else {
        (select_system_slot(category, bold), true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_required_hancom_and_latin_aliases_with_real_opentype_metrics() {
        let env = FontEnvironment::default_system();
        let expected: &[(&str, FontCategory)] = &[
            ("함초롬바탕", FontCategory::CjkSerif),
            ("함초롬돋움", FontCategory::CjkSans),
            ("HCR Dotum", FontCategory::CjkSans),
            ("HCR Batang", FontCategory::CjkSerif),
            ("맑은 고딕", FontCategory::CjkSans),
            ("바탕", FontCategory::CjkSerif),
            ("돋움", FontCategory::CjkSans),
            ("굴림", FontCategory::CjkSans),
            ("휴먼명조", FontCategory::CjkSerif),
            ("신명조", FontCategory::CjkSerif),
            ("궁서", FontCategory::CjkSerif),
            ("D2Coding", FontCategory::Monospace),
            ("Times New Roman", FontCategory::LatinSerif),
            ("Arial", FontCategory::LatinSans),
        ];

        for &(name, cat) in expected {
            let r1 = env.resolve(name, false);
            let r2 = env.resolve(name, false);
            assert_eq!(
                r1, r2,
                "FontEnvironment resolution must be deterministic for {name}"
            );
            assert_eq!(r1.category, cat, "Unexpected category for {name}");
            assert_eq!(
                r1.metrics,
                env.metrics_for(name, false),
                "Fast metrics_for must match resolve().metrics for {name}"
            );
            assert!(r1.metrics.units_per_em >= 500, "Invalid upem for {name}");
            assert!(
                r1.metrics.ascender_ratio > 0.70 && r1.metrics.ascender_ratio < 1.10,
                "Unexpected ascender_ratio {} for {name}",
                r1.metrics.ascender_ratio
            );
            assert!(
                r1.metrics.descender_ratio < 0.0,
                "Descender must be negative for {name}, got {}",
                r1.metrics.descender_ratio
            );
            let baseline = r1.metrics.baseline_offset_px(16.0);
            assert!(
                baseline > 11.2 && baseline < 16.8,
                "Baseline offset {baseline} out of range for {name}"
            );
        }

        // HCR Dotum and 함초롬돋움 must resolve to the exact same face & metrics (pic2 parity)
        let hcr_dotum = env.resolve("HCR Dotum", false);
        let hcr_dotum_kr = env.resolve("함초롬돋움", false);
        assert_eq!(hcr_dotum.canonical_alias, hcr_dotum_kr.canonical_alias);
        assert_eq!(hcr_dotum.system_path, hcr_dotum_kr.system_path);
        assert_eq!(hcr_dotum.metrics, hcr_dotum_kr.metrics);

        // Verify distinct system faces for serif vs sans vs mono when installed on Linux
        let serif = env.resolve("Times New Roman", false);
        let sans = env.resolve("Arial", false);
        let mono = env.resolve("D2Coding", false);
        let cjk_serif = env.resolve("함초롬바탕", false);
        let cjk_sans = env.resolve("함초롬돋움", false);
        if serif.system_path.is_some() && sans.system_path.is_some() && mono.system_path.is_some() {
            assert_ne!(serif.system_path, sans.system_path);
            assert_ne!(sans.system_path, mono.system_path);
            assert_ne!(cjk_serif.system_path, cjk_sans.system_path);
        }
    }

    #[test]
    fn custom_font_substitution_overrides_default_alias() {
        let mut env = FontEnvironment::new();
        env.add_substitution("MyBrandFont", "D2Coding");
        let r = env.resolve("MyBrandFont", false);
        assert_eq!(r.canonical_alias, "D2Coding");
        assert_eq!(r.category, FontCategory::Monospace);
    }

    #[test]
    fn font_dir_override_and_styled_italic_slot_selection() {
        let tmp = std::env::temp_dir().join(format!("hwp2x_font_dir_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).expect("create temp font dir");

        // Corrupt and empty files must fail closed (`None`) without panicking.
        std::fs::write(tmp.join("empty.ttf"), b"").expect("write empty");
        std::fs::write(tmp.join("corrupt.ttf"), b"not-a-valid-ttf").expect("write corrupt");
        assert!(
            load_face_from_dir(
                &tmp,
                &[("empty.ttf", 0), ("corrupt.ttf", 0), ("missing.ttf", 0)]
            )
            .is_none()
        );

        // Copying a real installed system font into the override dir must load cleanly.
        if let Some(sys_latin) = system_catalog().latin_sans_regular() {
            let bytes = std::fs::read(sys_latin.path).expect("read system font");
            std::fs::write(tmp.join("latin_sans_regular.ttf"), bytes).expect("copy font");
            let loaded =
                load_face_from_dir(&tmp, &[("latin_sans_regular.ttf", sys_latin.face_index)]);
            assert!(loaded.is_some(), "valid override font file must load");
            if let Some(slot) = loaded {
                assert!(slot.path.contains("latin_sans_regular.ttf"));
                assert!(slot.metrics.units_per_em >= 500);
            }
        }
        let _ = std::fs::remove_dir_all(&tmp);

        // Verify styled italic lookup distinguishes native italic face when installed.
        let (reg_slot, reg_synth) =
            select_system_slot_styled(FontCategory::LatinSerif, false, false);
        let (ita_slot, ita_synth) =
            select_system_slot_styled(FontCategory::LatinSerif, false, true);
        assert!(!reg_synth);
        if let (Some(reg), Some(ita)) = (reg_slot, ita_slot)
            && !ita_synth
        {
            assert_ne!(
                (reg.path, reg.face_index),
                (ita.path, ita.face_index),
                "native italic face must differ from regular face"
            );
        }
    }
}
