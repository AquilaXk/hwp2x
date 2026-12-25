//! Deterministic CSS3 Style-Sheet Compiler, Deduplicator & WCAG AA Dark-Mode Color Engine.
//!
//! Compiles Hancom [`Document`] / [`DocumentLossless`] styling tables (`CharShape`,
//! `ParaShape`, `BorderFill`, `StyleDef`, and per-`Section` geometry) into minimal,
//! byte-deterministic CSS3:
//! - Content-addressed deduplication of identical `CharShape`, `ParaShape`, `BorderFill`,
//!   and `StyleDef` declarations into compact utility + semantic classes (`cs-N`, `ps-N`,
//!   `bf-N`, `st-N`).
//! - CSS Paged Media Level 3 rules: `@page`, `@page :first`, `@page :left`, `@page :right`,
//!   per-section named `@page sec-N`, running headers/footers, `@top-center` / `@bottom-right`
//!   margin boxes (`content: counter(page) " / " counter(pages);`), and `@footnote`.
//! - CSS Grid & `subgrid` table layout with `border-collapse: collapse`, `rowspan`/`colspan`
//!   alignment helpers, sticky headers, and mobile `data-label` reflow.
//! - Automatic WCAG 2.1 AA (`>= 4.5:1`) dark-mode `@media (prefers-color-scheme: dark)` and
//!   `[data-theme="dark"]` HSL luminance inversion with perceptual saturation compensation.
//! - Korean / CJK typography defaults (`word-break: keep-all`, `line-break: strict`,
//!   `hanging-punctuation: allow-end last`).

use super::{
    EmbeddedFontAsset, PageNumberFormat, TypographyProfile, escape_css_string, sanitize_css_ident,
};
use crate::model::{
    Alignment, ApplyPageTarget, BorderEdge, BorderFill, BorderLineKind, BorderLineStyle,
    BreakLatinWord, BreakNonLatinWord, CharShape, ColumnDef, DocInfo, Document, DocumentLossless,
    FillBrush, GradientKind, HatchStyle, LineSpacingKind, OutlineType, PageDef, ParaShape,
    ParaVerticalAlign, RichBorderFill, ShadowType, StyleDef, SymMark, UnderlineKind,
    VerticalTextMode,
};
use crate::paint::fnv1a_64;
use crate::renderer::fast_fmt::{write_f2, write_f3, write_hex_color};
use crate::units::{ColorRef, HwpUnit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Default dark-mode paper surface color (`#121826`, deep slate navy).
pub const DARK_MODE_SURFACE: ColorRef = ColorRef::rgb(18, 24, 38);
/// Default dark-mode elevated surface (table header / callout: `#1C2538`).
pub const DARK_MODE_SURFACE_ALT: ColorRef = ColorRef::rgb(28, 37, 56);
/// Default dark-mode body ink color (`#EEF2F7`, high-contrast off-white).
pub const DARK_MODE_INK: ColorRef = ColorRef::rgb(238, 242, 247);
/// Default light-mode paper surface color (`#FFFFFF`).
pub const LIGHT_MODE_SURFACE: ColorRef = ColorRef::WHITE;
/// Default sepia-mode paper surface color (`#F8F1E3`).
pub const SEPIA_MODE_SURFACE: ColorRef = ColorRef::rgb(248, 241, 227);
/// Default sepia-mode body ink color (`#3B2F1E`).
pub const SEPIA_MODE_INK: ColorRef = ColorRef::rgb(59, 47, 30);

/// WCAG 2.1 Level AA minimum contrast ratio for normal body text (`4.5:1`).
pub const WCAG_AA_NORMAL_CONTRAST: f64 = 4.5;
/// WCAG 2.1 Level AA minimum contrast ratio for large text (`3.0:1`).
pub const WCAG_AA_LARGE_CONTRAST: f64 = 3.0;
/// WCAG 2.1 Level AAA minimum contrast ratio for normal text (`7.0:1`).
pub const WCAG_AAA_NORMAL_CONTRAST: f64 = 7.0;

/// HSL color representation (`h` in `[0, 360)`, `s` in `[0, 1]`, `l` in `[0, 1]`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CssColorHsl {
    pub h: f64,
    pub s: f64,
    pub l: f64,
}

impl CssColorHsl {
    /// Construct a clamped HSL color.
    pub fn new(h: f64, s: f64, l: f64) -> Self {
        let mut hue = h % 360.0;
        if hue < 0.0 {
            hue += 360.0;
        }
        Self {
            h: hue,
            s: s.clamp(0.0, 1.0),
            l: l.clamp(0.0, 1.0),
        }
    }

    /// Format as CSS `hsl(Hdeg S% L%)` notation.
    pub fn to_css_hsl(self) -> String {
        let mut out = String::with_capacity(28);
        out.push_str("hsl(");
        write_f2(&mut out, self.h);
        out.push(' ');
        write_f2(&mut out, self.s * 100.0);
        out.push_str("% ");
        write_f2(&mut out, self.l * 100.0);
        out.push_str("%)");
        out
    }
}

/// Convert a single 8-bit sRGB channel (`0..=255`) into linear light intensity `[0.0, 1.0]`
/// per IEC 61966-2-1 / WCAG 2.1 relative luminance definition.
#[inline]
pub fn srgb_channel_to_linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

/// Compute the WCAG 2.1 relative luminance `L` in `[0.0, 1.0]` for an sRGB [`ColorRef`].
#[inline]
pub fn relative_luminance(color: ColorRef) -> f64 {
    let r = srgb_channel_to_linear(color.r);
    let g = srgb_channel_to_linear(color.g);
    let b = srgb_channel_to_linear(color.b);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Compute the WCAG 2.1 contrast ratio between two sRGB colors (`1.0` to `21.0`).
#[inline]
pub fn wcag_contrast_ratio(fg: ColorRef, bg: ColorRef) -> f64 {
    let l1 = relative_luminance(fg);
    let l2 = relative_luminance(bg);
    let (brighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (brighter + 0.05) / (darker + 0.05)
}

/// Returns `true` if `fg` on `bg` meets WCAG 2.1 Level AA for normal text (`>= 4.5:1`).
#[inline]
pub fn meets_wcag_aa(fg: ColorRef, bg: ColorRef) -> bool {
    wcag_contrast_ratio(fg, bg) >= WCAG_AA_NORMAL_CONTRAST
}

/// Returns `true` if `fg` on `bg` meets WCAG 2.1 Level AA for large text (`>= 3.0:1`).
#[inline]
pub fn meets_wcag_aa_large(fg: ColorRef, bg: ColorRef) -> bool {
    wcag_contrast_ratio(fg, bg) >= WCAG_AA_LARGE_CONTRAST
}

/// Returns `true` if `fg` on `bg` meets WCAG 2.1 Level AAA for normal text (`>= 7.0:1`).
#[inline]
pub fn meets_wcag_aaa(fg: ColorRef, bg: ColorRef) -> bool {
    wcag_contrast_ratio(fg, bg) >= WCAG_AAA_NORMAL_CONTRAST
}

/// Convert sRGB [`ColorRef`] to [`CssColorHsl`].
pub fn rgb_to_hsl(color: ColorRef) -> CssColorHsl {
    let r = f64::from(color.r) / 255.0;
    let g = f64::from(color.g) / 255.0;
    let b = f64::from(color.b) / 255.0;

    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let l = (max + min) * 0.5;

    if delta <= 1e-9 {
        return CssColorHsl { h: 0.0, s: 0.0, l };
    }

    let s = if l < 0.5 {
        delta / (max + min)
    } else {
        delta / (2.0 - max - min)
    };

    let mut h = if (max - r).abs() <= 1e-9 {
        ((g - b) / delta) + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() <= 1e-9 {
        ((b - r) / delta) + 2.0
    } else {
        ((r - g) / delta) + 4.0
    };
    h *= 60.0;

    CssColorHsl::new(h, s, l)
}

/// Convert [`CssColorHsl`] back to sRGB [`ColorRef`].
pub fn hsl_to_rgb(hsl: CssColorHsl) -> ColorRef {
    let h = hsl.h / 360.0;
    let s = hsl.s.clamp(0.0, 1.0);
    let l = hsl.l.clamp(0.0, 1.0);

    if s <= 1e-9 {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return ColorRef::rgb(v, v, v);
    }

    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;

    let r = hue_to_rgb(p, q, h + 1.0 / 3.0);
    let g = hue_to_rgb(p, q, h);
    let b = hue_to_rgb(p, q, h - 1.0 / 3.0);

    ColorRef::rgb(
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

#[inline]
fn hue_to_rgb(p: f64, q: f64, mut t: f64) -> f64 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

/// Invert and perceptually adapt a foreground text color for dark mode via HSL luminance
/// inversion, guaranteeing WCAG contrast ratio `>= min_contrast` against `dark_surface`.
///
/// Strategy:
/// 1. Convert `fg` to HSL, preserving hue (`h`).
/// 2. Soften overly harsh chroma (`s`) slightly when moving onto a dark surface so text
///    does not vibrate visually on OLED displays.
/// 3. Reflect luminance around a dark-paper fulcrum: dark inks (`l < 0.55`) map into crisp
///    light tones (`l' = 1.0 - l * 0.85`), while already-light inks are nudged into the
///    high-luminance band so white-on-light doesn't accidentally invert to invisible black-on-dark.
/// 4. Perform a deterministic binary/step search upward in HSL lightness until
///    `wcag_contrast_ratio(candidate, dark_surface) >= min_contrast`, falling back to
///    desaturating toward pure light ink if a saturated hue cannot reach `min_contrast` at
///    its current saturation.
pub fn invert_luminance_for_dark_mode(
    fg: ColorRef,
    dark_surface: ColorRef,
    min_contrast: f64,
) -> ColorRef {
    let target = min_contrast.clamp(1.5, 18.0);
    let surface_lum = relative_luminance(dark_surface);
    let hsl = rgb_to_hsl(fg);

    // Near-achromatic dark colors (black, charcoal, slate gray) map cleanly to cool off-white.
    let base_s = if hsl.s < 0.08 {
        hsl.s * 0.5
    } else {
        (hsl.s * 0.88).min(0.85)
    };

    // Reflect luminance: preserve relative visual hierarchy between black ink and muted gray.
    let inverted_l = if hsl.l <= 0.55 {
        // 0.0 (black) -> 0.93, 0.55 (mid gray) -> 0.66
        (0.93 - hsl.l * 0.49).clamp(0.60, 0.95)
    } else {
        // Light accent on white (e.g., yellow/cyan) -> keep readable on dark surface
        hsl.l.clamp(0.68, 0.94)
    };

    let mut candidate_hsl = CssColorHsl::new(hsl.h, base_s, inverted_l);
    let mut candidate = hsl_to_rgb(candidate_hsl);

    if wcag_contrast_ratio(candidate, dark_surface) >= target {
        return candidate;
    }

    // If dark_surface is actually dark (normal case), brighten lightness monotonically.
    if surface_lum < 0.5 {
        let mut lo = candidate_hsl.l;
        let mut hi = 0.98;
        for _ in 0..16 {
            let mid = (lo + hi) * 0.5;
            let probe = hsl_to_rgb(CssColorHsl::new(candidate_hsl.h, candidate_hsl.s, mid));
            if wcag_contrast_ratio(probe, dark_surface) >= target {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        candidate_hsl.l = hi;
        candidate = hsl_to_rgb(candidate_hsl);

        // If still below target (e.g. extreme blue hue with very high saturation), gently desaturate.
        if wcag_contrast_ratio(candidate, dark_surface) < target {
            let mut s_hi = candidate_hsl.s;
            let mut s_lo = 0.0;
            for _ in 0..12 {
                let s_mid = (s_lo + s_hi) * 0.5;
                let probe = hsl_to_rgb(CssColorHsl::new(candidate_hsl.h, s_mid, 0.94));
                if wcag_contrast_ratio(probe, dark_surface) >= target {
                    s_lo = s_mid;
                    candidate = probe;
                } else {
                    s_hi = s_mid;
                }
            }
        }

        if wcag_contrast_ratio(candidate, dark_surface) < target {
            candidate = ColorRef::WHITE;
        }
    } else {
        // Light surface fallback: darken lightness monotonically.
        let mut lo = 0.02;
        let mut hi = candidate_hsl.l;
        for _ in 0..16 {
            let mid = (lo + hi) * 0.5;
            let probe = hsl_to_rgb(CssColorHsl::new(candidate_hsl.h, candidate_hsl.s, mid));
            if wcag_contrast_ratio(probe, dark_surface) >= target {
                lo = mid;
                candidate = probe;
            } else {
                hi = mid;
            }
        }
        if wcag_contrast_ratio(candidate, dark_surface) < target {
            candidate = ColorRef::BLACK;
        }
    }

    candidate
}

/// Adapt a light-mode surface/shading/background color (e.g., table header `#F0F4F8` or
/// highlight yellow `#FFF3B0`) into a dark-mode surface that preserves hue while staying
/// visually harmonious on `dark_base` and leaving enough luminance headroom for light text.
pub fn adapt_surface_for_dark_mode(bg: ColorRef, dark_base: ColorRef) -> ColorRef {
    let base_hsl = rgb_to_hsl(dark_base);
    let hsl = rgb_to_hsl(bg);

    // Pure white or near-white maps directly to dark base surface.
    if hsl.l >= 0.97 && hsl.s <= 0.05 {
        return dark_base;
    }

    // Invert lightness into the dark elevation band [base_l + 0.02, 0.28].
    let target_l = if hsl.l > 0.5 {
        let darkness_delta = (1.0 - hsl.l) * 0.45;
        (base_hsl.l + 0.04 + darkness_delta).clamp(0.11, 0.26)
    } else {
        // Already dark fill (e.g., dark navy banner): retain dark richness slightly elevated.
        hsl.l.clamp(0.14, 0.30)
    };

    let target_s = if hsl.s < 0.06 {
        base_hsl.s.min(0.22)
    } else {
        (hsl.s * 0.65).clamp(0.12, 0.58)
    };

    let target_h = if hsl.s < 0.06 { base_hsl.h } else { hsl.h };
    hsl_to_rgb(CssColorHsl::new(target_h, target_s, target_l))
}

/// Adapt a border color for dark mode so subtle borders remain legible without glaring white lines.
pub fn adapt_border_for_dark_mode(border: ColorRef, dark_surface: ColorRef) -> ColorRef {
    let hsl = rgb_to_hsl(border);
    let target_l = if hsl.l < 0.35 {
        // Dark border (e.g. black table grid) -> muted slate gray on dark mode
        (0.42 - hsl.l * 0.2).clamp(0.32, 0.52)
    } else {
        (0.55 - (hsl.l - 0.35) * 0.25).clamp(0.28, 0.50)
    };
    let target_s = (hsl.s * 0.55).min(0.45);
    let candidate = hsl_to_rgb(CssColorHsl::new(hsl.h, target_s, target_l));
    if wcag_contrast_ratio(candidate, dark_surface) < 1.8 {
        ColorRef::rgb(78, 92, 118)
    } else {
        candidate
    }
}

/// Single CSS property-value declaration.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct CssDeclaration {
    pub property: String,
    pub value: String,
}

impl CssDeclaration {
    pub fn new(property: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            property: property.into(),
            value: value.into(),
        }
    }
}

/// Canonical, sorted declaration block used as an exact deduplication key.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct CssDeclarationBlock {
    declarations: BTreeMap<String, String>,
}

impl CssDeclarationBlock {
    pub fn new() -> Self {
        Self {
            declarations: BTreeMap::new(),
        }
    }

    pub fn set(&mut self, property: impl Into<String>, value: impl Into<String>) {
        let prop = property.into();
        let val = value.into();
        if !prop.is_empty() && !val.is_empty() {
            self.declarations.insert(prop, val);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.declarations.is_empty()
    }

    pub fn len(&self) -> usize {
        self.declarations.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.declarations
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Deterministic FNV-1a 64-bit fingerprint over sorted `property:value;` pairs.
    pub fn fingerprint(&self) -> u64 {
        let mut buf = String::with_capacity(self.declarations.len() * 24);
        for (k, v) in &self.declarations {
            buf.push_str(k);
            buf.push(':');
            buf.push_str(v);
            buf.push(';');
        }
        fnv1a_64(buf.as_bytes())
    }

    /// Render the declaration block body (`  prop: val;\n` or minified `prop:val;`).
    pub fn write_css(&self, out: &mut String, minify: bool) {
        if minify {
            let mut first = true;
            for (k, v) in &self.declarations {
                if !first {
                    out.push(';');
                }
                first = false;
                out.push_str(k);
                out.push(':');
                out.push_str(v);
            }
        } else {
            for (k, v) in &self.declarations {
                out.push_str("  ");
                out.push_str(k);
                out.push_str(": ");
                out.push_str(v);
                out.push_str(";\n");
            }
        }
    }
}

/// Configuration for [`CssCompiler`].
#[derive(Debug, Clone, PartialEq)]
pub struct CssCompilerOptions {
    pub typography_profile: TypographyProfile,
    pub page_number_format: PageNumberFormat,
    pub include_paged_media: bool,
    pub include_dark_mode: bool,
    pub include_sepia_mode: bool,
    pub include_grid_tables: bool,
    pub include_korean_typography: bool,
    pub suppress_first_page_header: bool,
    pub dark_mode_min_contrast: f64,
    pub dark_surface: ColorRef,
    pub dark_surface_alt: ColorRef,
    pub minify: bool,
    pub class_prefix: String,
    pub custom_css: Option<String>,
}

impl Default for CssCompilerOptions {
    fn default() -> Self {
        Self {
            typography_profile: TypographyProfile::KoreanDefault,
            page_number_format: PageNumberFormat::PageOfPages,
            include_paged_media: true,
            include_dark_mode: true,
            include_sepia_mode: true,
            include_grid_tables: true,
            include_korean_typography: true,
            suppress_first_page_header: true,
            dark_mode_min_contrast: WCAG_AA_NORMAL_CONTRAST,
            dark_surface: DARK_MODE_SURFACE,
            dark_surface_alt: DARK_MODE_SURFACE_ALT,
            minify: false,
            class_prefix: "hwp".to_string(),
            custom_css: None,
        }
    }
}

/// Statistics collected during CSS compilation and deduplication.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CssDeduplicationStats {
    pub input_char_shapes: usize,
    pub unique_char_classes: usize,
    pub input_para_shapes: usize,
    pub unique_para_classes: usize,
    pub input_border_fills: usize,
    pub unique_border_classes: usize,
    pub input_styles: usize,
    pub unique_style_classes: usize,
    pub total_rules_emitted: usize,
    pub rules_eliminated: usize,
    pub bytes_saved_estimate: usize,
    pub min_dark_contrast_ratio: f64,
}

/// Audited foreground/background color pair generated for dark mode.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DarkColorAuditEntry {
    pub original_fg: ColorRef,
    pub dark_fg: ColorRef,
    pub dark_bg: ColorRef,
    pub contrast_ratio: f64,
}

/// Output of [`CssCompiler::compile`], containing full CSS3 plus class lookup tables.
#[derive(Debug, Clone)]
pub struct CompiledStylesheet {
    /// Complete combined stylesheet (tokens + reset + Korean typography + utility/semantic
    /// rules + grid tables + `@page` paged media + dark/sepia mode + `@font-face` + custom CSS).
    pub css_text: String,
    /// Standalone dark-mode CSS slice (`@media (prefers-color-scheme: dark)` + `[data-theme="dark"]`).
    pub dark_mode_css: String,
    /// Standalone CSS Paged Media slice (`@page`, `:first`, `:left`, `:right`, per-section).
    pub paged_media_css: String,
    /// Standalone CSS Grid / Subgrid table stylesheet slice.
    pub table_grid_css: String,
    /// Map from `CharShape.id` -> deduplicated CSS class name (e.g. `"hwp-cs-0"`).
    pub char_class_map: BTreeMap<u16, String>,
    /// Map from `ParaShape.id` -> deduplicated CSS class name (e.g. `"hwp-ps-0"`).
    pub para_class_map: BTreeMap<u16, String>,
    /// Map from `BorderFill.id` -> deduplicated CSS class name (e.g. `"hwp-bf-0"`).
    pub border_class_map: BTreeMap<u16, String>,
    /// Map from `StyleDef.id` -> deduplicated semantic CSS class name (e.g. `"hwp-st-normal"`).
    pub style_class_map: BTreeMap<u16, String>,
    /// Map from section index -> named `@page` identifier (`"sec-0"`, `"sec-1"`, ...).
    pub section_page_names: BTreeMap<usize, String>,
    /// Audited dark-mode contrast checks for every compiled foreground color.
    pub dark_color_audit: Vec<DarkColorAuditEntry>,
    /// Deduplication & contrast metrics.
    pub stats: CssDeduplicationStats,
}

impl CompiledStylesheet {
    /// Lookup deduplicated CSS class for a `CharShape` ID.
    pub fn char_class(&self, id: u16) -> Option<&str> {
        self.char_class_map.get(&id).map(String::as_str)
    }

    /// Lookup deduplicated CSS class for a `ParaShape` ID.
    pub fn para_class(&self, id: u16) -> Option<&str> {
        self.para_class_map.get(&id).map(String::as_str)
    }

    /// Lookup deduplicated CSS class for a `BorderFill` ID.
    pub fn border_class(&self, id: u16) -> Option<&str> {
        self.border_class_map.get(&id).map(String::as_str)
    }

    /// Lookup deduplicated semantic CSS class for a `StyleDef` ID.
    pub fn style_class(&self, id: u16) -> Option<&str> {
        self.style_class_map.get(&id).map(String::as_str)
    }

    /// Lookup named `@page` token for a section index.
    pub fn section_page_name(&self, section_idx: usize) -> Option<&str> {
        self.section_page_names
            .get(&section_idx)
            .map(String::as_str)
    }
}

/// Deterministic CSS3 Style-Sheet Compiler & Deduplicator.
#[derive(Debug, Clone)]
pub struct CssCompiler {
    options: CssCompilerOptions,
}

impl CssCompiler {
    pub fn new(options: CssCompilerOptions) -> Self {
        Self { options }
    }

    pub fn with_defaults() -> Self {
        Self::new(CssCompilerOptions::default())
    }

    pub fn options(&self) -> &CssCompilerOptions {
        &self.options
    }

    /// Compile a complete deduplicated stylesheet for a [`Document`].
    pub fn compile(&self, doc: &Document, fonts: &[EmbeddedFontAsset]) -> CompiledStylesheet {
        self.compile_internal(doc, None, fonts)
    }

    /// Compile a complete deduplicated stylesheet for a [`DocumentLossless`], utilizing
    /// rich border fills (gradients, hatches, diagonal hints) when available.
    pub fn compile_lossless(
        &self,
        lossless: &DocumentLossless,
        fonts: &[EmbeddedFontAsset],
    ) -> CompiledStylesheet {
        self.compile_internal(&lossless.document, Some(lossless), fonts)
    }

    fn compile_internal(
        &self,
        doc: &Document,
        lossless: Option<&DocumentLossless>,
        fonts: &[EmbeddedFontAsset],
    ) -> CompiledStylesheet {
        let prefix = sanitize_css_ident(&self.options.class_prefix, "hwp");
        let mut stats = CssDeduplicationStats {
            input_char_shapes: doc.doc_info.char_shapes.len(),
            input_para_shapes: doc.doc_info.para_shapes.len(),
            input_border_fills: doc.doc_info.border_fills.len(),
            input_styles: doc.doc_info.styles.len(),
            min_dark_contrast_ratio: 21.0,
            ..CssDeduplicationStats::default()
        };

        let mut dark_color_audit: Vec<DarkColorAuditEntry> = Vec::new();
        let mut dark_overrides: Vec<(String, CssDeclarationBlock)> = Vec::new();

        // 1. Deduplicate CharShapes
        let mut char_dedup: BTreeMap<CssDeclarationBlock, String> = BTreeMap::new();
        let mut char_rules: Vec<(String, CssDeclarationBlock)> = Vec::new();
        let mut char_class_map: BTreeMap<u16, String> = BTreeMap::new();

        for cs in &doc.doc_info.char_shapes {
            let block = self.compile_char_shape(&doc.doc_info, cs);
            if block.is_empty() {
                continue;
            }
            if let Some(existing_cls) = char_dedup.get(&block) {
                char_class_map.insert(cs.id, existing_cls.clone());
                stats.rules_eliminated += 1;
                stats.bytes_saved_estimate += estimate_block_bytes(existing_cls, &block);
            } else {
                let cls = format!("{prefix}-cs-{}", char_rules.len());
                char_dedup.insert(block.clone(), cls.clone());
                char_class_map.insert(cs.id, cls.clone());

                if self.options.include_dark_mode {
                    let dark_block = self.compile_char_shape_dark(cs, &mut dark_color_audit);
                    if !dark_block.is_empty() {
                        dark_overrides.push((format!(".{cls}"), dark_block));
                    }
                }
                char_rules.push((cls, block));
            }
        }
        stats.unique_char_classes = char_rules.len();

        // 2. Deduplicate ParaShapes
        let mut para_dedup: BTreeMap<CssDeclarationBlock, String> = BTreeMap::new();
        let mut para_rules: Vec<(String, CssDeclarationBlock)> = Vec::new();
        let mut para_class_map: BTreeMap<u16, String> = BTreeMap::new();

        for ps in &doc.doc_info.para_shapes {
            let block = self.compile_para_shape(ps);
            if block.is_empty() {
                continue;
            }
            if let Some(existing_cls) = para_dedup.get(&block) {
                para_class_map.insert(ps.id, existing_cls.clone());
                stats.rules_eliminated += 1;
                stats.bytes_saved_estimate += estimate_block_bytes(existing_cls, &block);
            } else {
                let cls = format!("{prefix}-ps-{}", para_rules.len());
                para_dedup.insert(block.clone(), cls.clone());
                para_class_map.insert(ps.id, cls.clone());
                para_rules.push((cls, block));
            }
        }
        stats.unique_para_classes = para_rules.len();

        // 3. Deduplicate BorderFills (upgraded with RichBorderFill if lossless)
        let rich_bf_map: BTreeMap<u16, &RichBorderFill> = lossless
            .map(|l| {
                l.doc_info_ext
                    .rich_border_fills
                    .iter()
                    .map(|rbf| (rbf.id, rbf))
                    .collect()
            })
            .unwrap_or_default();

        let mut border_dedup: BTreeMap<CssDeclarationBlock, String> = BTreeMap::new();
        let mut border_rules: Vec<(String, CssDeclarationBlock)> = Vec::new();
        let mut border_class_map: BTreeMap<u16, String> = BTreeMap::new();

        for bf in &doc.doc_info.border_fills {
            let rich = rich_bf_map.get(&bf.id).copied();
            let block = self.compile_border_fill(bf, rich);
            if block.is_empty() {
                continue;
            }
            if let Some(existing_cls) = border_dedup.get(&block) {
                border_class_map.insert(bf.id, existing_cls.clone());
                stats.rules_eliminated += 1;
                stats.bytes_saved_estimate += estimate_block_bytes(existing_cls, &block);
            } else {
                let cls = format!("{prefix}-bf-{}", border_rules.len());
                border_dedup.insert(block.clone(), cls.clone());
                border_class_map.insert(bf.id, cls.clone());

                if self.options.include_dark_mode {
                    let dark_block = self.compile_border_fill_dark(bf);
                    if !dark_block.is_empty() {
                        dark_overrides.push((format!(".{cls}"), dark_block));
                    }
                }
                border_rules.push((cls, block));
            }
        }
        stats.unique_border_classes = border_rules.len();

        // 4. Deduplicate Semantic StyleDefs
        let mut style_dedup: BTreeMap<CssDeclarationBlock, String> = BTreeMap::new();
        let mut style_rules: Vec<(String, CssDeclarationBlock)> = Vec::new();
        let mut style_class_map: BTreeMap<u16, String> = BTreeMap::new();

        for st in &doc.doc_info.styles {
            let block = self.compile_style_def(&doc.doc_info, st);
            if block.is_empty() {
                continue;
            }
            if let Some(existing_cls) = style_dedup.get(&block) {
                style_class_map.insert(st.id, existing_cls.clone());
                stats.rules_eliminated += 1;
                stats.bytes_saved_estimate += estimate_block_bytes(existing_cls, &block);
            } else {
                let slug = style_slug(st);
                let cls = format!("{prefix}-st-{slug}-{}", style_rules.len());
                style_dedup.insert(block.clone(), cls.clone());
                style_class_map.insert(st.id, cls.clone());
                style_rules.push((cls, block));
            }
        }
        stats.unique_style_classes = style_rules.len();

        // Audit baseline dark-mode body ink contrast too
        let base_dark_contrast = wcag_contrast_ratio(DARK_MODE_INK, self.options.dark_surface);
        dark_color_audit.push(DarkColorAuditEntry {
            original_fg: ColorRef::BLACK,
            dark_fg: DARK_MODE_INK,
            dark_bg: self.options.dark_surface,
            contrast_ratio: base_dark_contrast,
        });
        for entry in &dark_color_audit {
            if entry.contrast_ratio < stats.min_dark_contrast_ratio {
                stats.min_dark_contrast_ratio = entry.contrast_ratio;
            }
        }

        stats.total_rules_emitted =
            char_rules.len() + para_rules.len() + border_rules.len() + style_rules.len();

        // 5. Build CSS Paged Media rules
        let mut section_page_names = BTreeMap::new();
        let paged_media_css = if self.options.include_paged_media {
            self.compile_paged_media(doc, &prefix, &mut section_page_names)
        } else {
            String::new()
        };

        // 6. Build CSS Grid / Subgrid table layout rules
        let table_grid_css = if self.options.include_grid_tables {
            self.compile_table_grid_css(&prefix)
        } else {
            String::new()
        };

        // 7. Build Dark-Mode & Sepia-Mode CSS
        let dark_mode_css = if self.options.include_dark_mode {
            self.compile_dark_mode_css(&dark_overrides)
        } else {
            String::new()
        };

        // 8. Assemble full deterministic CSS3 stylesheet
        let mut css_text = String::with_capacity(12_288);
        css_text.push_str("/* hwp2x WebPublisherPro — Compiled & Deduplicated CSS3 */\n");

        // Embedded @font-face declarations
        if !fonts.is_empty() {
            append_font_face_rules(&mut css_text, fonts);
        }

        // Design tokens & typography profile
        self.append_root_tokens(&mut css_text);
        self.append_base_typography(&mut css_text, &prefix);

        // Utility classes
        self.append_utility_classes(&mut css_text, &prefix);

        // Deduplicated document style rules
        if !char_rules.is_empty() {
            css_text.push_str("\n/* Deduplicated Character Shapes */\n");
            for (cls, block) in &char_rules {
                write_css_rule(
                    &mut css_text,
                    &format!(".{cls}"),
                    block,
                    self.options.minify,
                );
            }
        }
        if !para_rules.is_empty() {
            css_text.push_str("\n/* Deduplicated Paragraph Shapes */\n");
            for (cls, block) in &para_rules {
                write_css_rule(
                    &mut css_text,
                    &format!(".{cls}"),
                    block,
                    self.options.minify,
                );
            }
        }
        if !border_rules.is_empty() {
            css_text.push_str("\n/* Deduplicated Border & Fill Styles */\n");
            for (cls, block) in &border_rules {
                write_css_rule(
                    &mut css_text,
                    &format!(".{cls}"),
                    block,
                    self.options.minify,
                );
            }
        }
        if !style_rules.is_empty() {
            css_text.push_str("\n/* Deduplicated Semantic Styles */\n");
            for (cls, block) in &style_rules {
                write_css_rule(
                    &mut css_text,
                    &format!(".{cls}"),
                    block,
                    self.options.minify,
                );
            }
        }

        // Section column & writing-mode rules
        self.append_section_layout_rules(&mut css_text, doc, &prefix, &section_page_names);

        // Table Grid / Subgrid rules
        if !table_grid_css.is_empty() {
            css_text.push('\n');
            css_text.push_str(&table_grid_css);
        }

        // MathML, Figures, Footnotes, Ruby/Dutmal rules
        self.append_semantic_component_css(&mut css_text, &prefix);

        // Paged Media Level 3 rules
        if !paged_media_css.is_empty() {
            css_text.push('\n');
            css_text.push_str(&paged_media_css);
        }

        // Dark-mode & Sepia-mode rules
        if !dark_mode_css.is_empty() {
            css_text.push('\n');
            css_text.push_str(&dark_mode_css);
        }
        if self.options.include_sepia_mode {
            css_text.push('\n');
            append_sepia_mode_css(&mut css_text);
        }

        // Light-paper print override so dark-mode screen viewers still print cleanly on white paper
        append_print_reset_css(&mut css_text, &prefix);

        // Optional sanitized user custom CSS (strips `</style` breakout attempts)
        if let Some(custom) = &self.options.custom_css {
            let safe_custom = sanitize_embedded_css(custom);
            if !safe_custom.trim().is_empty() {
                css_text.push_str("\n/* Custom Author CSS */\n");
                css_text.push_str(&safe_custom);
                css_text.push('\n');
            }
        }

        CompiledStylesheet {
            css_text,
            dark_mode_css,
            paged_media_css,
            table_grid_css,
            char_class_map,
            para_class_map,
            border_class_map,
            style_class_map,
            section_page_names,
            dark_color_audit,
            stats,
        }
    }

    /// Compile a single [`CharShape`] into canonical sorted CSS declarations.
    pub fn compile_char_shape(&self, doc_info: &DocInfo, cs: &CharShape) -> CssDeclarationBlock {
        let mut b = CssDeclarationBlock::new();

        // Font family with Hangul + Latin script stack
        let ko_font = doc_info.font_name(cs.font_ids[0]);
        let latin_font = doc_info.font_name(cs.font_ids[1]);
        let fallback = doc_info.font_css(cs.font_ids[0]);
        let font_stack = build_font_family_stack(ko_font, latin_font, fallback);
        b.set("font-family", font_stack);

        // Font size in pt
        let pt = cs.base_size.to_pt().clamp(4.0, 240.0);
        let mut sz = String::with_capacity(12);
        write_f2(&mut sz, pt);
        sz.push_str("pt");
        b.set("font-size", sz);

        if cs.bold {
            b.set("font-weight", "700");
        }
        if cs.italic {
            b.set("font-style", "italic");
        }

        // Text decorations (underline / overline / strikeout)
        let mut deco_lines: Vec<&str> = Vec::new();
        match cs.underline {
            UnderlineKind::Bottom => deco_lines.push("underline"),
            UnderlineKind::Top => deco_lines.push("overline"),
            UnderlineKind::Center => deco_lines.push("line-through"),
            UnderlineKind::None => {}
        }
        if cs.strikeout && !deco_lines.contains(&"line-through") {
            deco_lines.push("line-through");
        }
        if !matches!(cs.overline_shape, BorderLineStyle::None) && !deco_lines.contains(&"overline")
        {
            deco_lines.push("overline");
        }
        if !deco_lines.is_empty() {
            b.set("text-decoration-line", deco_lines.join(" "));
            let deco_style = border_line_style_to_decoration(cs.underline_shape);
            if deco_style != "solid" {
                b.set("text-decoration-style", deco_style);
            }
            if cs.underline != UnderlineKind::None && cs.underline_color != ColorRef::BLACK {
                let mut col = String::with_capacity(8);
                write_hex_color(&mut col, cs.underline_color);
                b.set("text-decoration-color", col);
            }
        }

        // Text color
        if cs.text_color != ColorRef::BLACK {
            let mut col = String::with_capacity(8);
            write_hex_color(&mut col, cs.text_color);
            b.set("color", col);
        }

        // Highlight / shade background
        if let Some(shade) = cs.shade_color {
            let mut col = String::with_capacity(8);
            write_hex_color(&mut col, shade);
            b.set("background-color", col);
            b.set("padding", "0 0.12em");
            b.set("border-radius", "2px");
        }

        // Letter spacing (Hancom spacing_percent: percentage of em)
        if cs.spacing_percent != 0 {
            let em = f64::from(cs.spacing_percent) / 100.0;
            let mut ls = String::with_capacity(12);
            write_f3(&mut ls, em);
            ls.push_str("em");
            b.set("letter-spacing", ls);
        }

        // Horizontal width ratio scaling
        if cs.ratio_percent != 0 && cs.ratio_percent != 100 {
            let scale = (f64::from(cs.ratio_percent) / 100.0).clamp(0.5, 2.0);
            let mut tr = String::with_capacity(24);
            tr.push_str("scaleX(");
            write_f3(&mut tr, scale);
            tr.push(')');
            b.set("display", "inline-block");
            b.set("transform", tr);
            b.set("transform-origin", "left baseline");
        }

        // Superscript / subscript
        if cs.superscript {
            b.set("vertical-align", "super");
            b.set("font-size", "0.72em");
            b.set("line-height", "0");
        } else if cs.subscript {
            b.set("vertical-align", "sub");
            b.set("font-size", "0.72em");
            b.set("line-height", "0");
        }

        // Shadow / outline / emboss / engrave
        if cs.shadow || !matches!(cs.shadow_type, ShadowType::None) {
            let ox = f64::from(cs.shadow_offset_x) * 0.01;
            let oy = f64::from(cs.shadow_offset_y) * 0.01;
            let mut sh = String::with_capacity(32);
            write_f2(&mut sh, ox);
            sh.push_str("em ");
            write_f2(&mut sh, oy);
            sh.push_str("em 0.06em ");
            write_hex_color(&mut sh, cs.shadow_color);
            b.set("text-shadow", sh);
        } else if cs.emboss {
            b.set(
                "text-shadow",
                "-0.04em -0.04em 0 rgba(255,255,255,0.75), 0.04em 0.04em 0 rgba(0,0,0,0.35)",
            );
        } else if cs.engrave {
            b.set(
                "text-shadow",
                "0.04em 0.04em 0 rgba(255,255,255,0.75), -0.04em -0.04em 0 rgba(0,0,0,0.35)",
            );
        }

        if cs.outline || !matches!(cs.outline_type, OutlineType::None) {
            let mut stroke = String::with_capacity(24);
            stroke.push_str("0.4px ");
            write_hex_color(&mut stroke, cs.text_color);
            b.set("-webkit-text-stroke", stroke);
            b.set("color", "transparent");
        }

        // Emphasis mark (강조점)
        if let Some(emphasis) = sym_mark_to_css(cs.sym_mark) {
            b.set("text-emphasis", emphasis);
            b.set("-webkit-text-emphasis", emphasis);
            b.set("text-emphasis-position", "over right");
        }

        if cs.use_kerning {
            b.set("font-kerning", "normal");
        }

        b
    }

    fn compile_char_shape_dark(
        &self,
        cs: &CharShape,
        audit: &mut Vec<DarkColorAuditEntry>,
    ) -> CssDeclarationBlock {
        let mut b = CssDeclarationBlock::new();
        let target_bg = cs
            .shade_color
            .map(|bg| adapt_surface_for_dark_mode(bg, self.options.dark_surface))
            .unwrap_or(self.options.dark_surface);

        if let Some(shade) = cs.shade_color {
            let dark_bg = adapt_surface_for_dark_mode(shade, self.options.dark_surface);
            let mut col = String::with_capacity(8);
            write_hex_color(&mut col, dark_bg);
            b.set("background-color", col);
        }

        if cs.text_color != ColorRef::BLACK || cs.shade_color.is_some() {
            let dark_fg = invert_luminance_for_dark_mode(
                cs.text_color,
                target_bg,
                self.options.dark_mode_min_contrast,
            );
            let ratio = wcag_contrast_ratio(dark_fg, target_bg);
            audit.push(DarkColorAuditEntry {
                original_fg: cs.text_color,
                dark_fg,
                dark_bg: target_bg,
                contrast_ratio: ratio,
            });
            let mut col = String::with_capacity(8);
            write_hex_color(&mut col, dark_fg);
            b.set("color", col);
        }

        b
    }

    /// Compile a single [`ParaShape`] into canonical sorted CSS declarations.
    pub fn compile_para_shape(&self, ps: &ParaShape) -> CssDeclarationBlock {
        let mut b = CssDeclarationBlock::new();

        // Alignment
        match ps.alignment {
            Alignment::Left => b.set("text-align", "left"),
            Alignment::Right => b.set("text-align", "right"),
            Alignment::Center => b.set("text-align", "center"),
            Alignment::Justify => b.set("text-align", "justify"),
            Alignment::Distribute => {
                b.set("text-align", "justify");
                b.set("text-align-last", "justify");
                b.set("text-justify", "inter-character");
            }
            Alignment::DistributeSpace => {
                b.set("text-align", "justify");
                b.set("text-align-last", "justify");
                b.set("text-justify", "inter-word");
            }
        }

        // Margins & spacing
        if ps.margin_left != HwpUnit::ZERO {
            b.set("margin-inline-start", fmt_pt(ps.margin_left.to_pt()));
        }
        if ps.margin_right != HwpUnit::ZERO {
            b.set("margin-inline-end", fmt_pt(ps.margin_right.to_pt()));
        }
        if ps.space_before != HwpUnit::ZERO {
            b.set("margin-block-start", fmt_pt(ps.space_before.to_pt()));
        }
        if ps.space_after != HwpUnit::ZERO {
            b.set("margin-block-end", fmt_pt(ps.space_after.to_pt()));
        }

        // First-line / hanging indent
        if ps.indent != HwpUnit::ZERO {
            let indent_pt = ps.indent.to_pt();
            b.set("text-indent", fmt_pt(indent_pt));
            if indent_pt < 0.0 {
                // Hanging indent: push padding-inline-start so negative indent stays inside frame
                b.set("padding-inline-start", fmt_pt(indent_pt.abs()));
            }
        }

        // Line spacing
        match ps.line_spacing_kind {
            LineSpacingKind::Percent => {
                let pct = (f64::from(ps.line_spacing_value.max(80)) / 100.0).clamp(1.0, 4.0);
                let mut lh = String::with_capacity(8);
                write_f2(&mut lh, pct);
                b.set("line-height", lh);
            }
            LineSpacingKind::Fixed => {
                let pt = HwpUnit::new(ps.line_spacing_value.max(600)).to_pt();
                b.set("line-height", fmt_pt(pt));
            }
            LineSpacingKind::BetweenLines => {
                let extra_pt = HwpUnit::new(ps.line_spacing_value.max(0)).to_pt();
                let mut lh = String::with_capacity(20);
                lh.push_str("calc(1em + ");
                write_f2(&mut lh, extra_pt);
                lh.push_str("pt)");
                b.set("line-height", lh);
            }
            LineSpacingKind::AtLeast => {
                let min_pt = HwpUnit::new(ps.line_spacing_value.max(800)).to_pt();
                let mut lh = String::with_capacity(24);
                lh.push_str("max(1.25em, ");
                write_f2(&mut lh, min_pt);
                lh.push_str("pt)");
                b.set("line-height", lh);
            }
        }

        // Word-breaking rules honoring Korean/Latin Hancom IR semantics
        match ps.break_non_latin_word {
            BreakNonLatinWord::Word => b.set("word-break", "keep-all"),
            BreakNonLatinWord::Char => b.set("word-break", "break-all"),
        }
        match ps.break_latin_word {
            BreakLatinWord::KeepWord => b.set("overflow-wrap", "break-word"),
            BreakLatinWord::Hyphenation => {
                b.set("hyphens", "auto");
                b.set("overflow-wrap", "break-word");
            }
            BreakLatinWord::BreakWord => b.set("overflow-wrap", "anywhere"),
        }

        // Pagination / widow-orphan flow control
        if ps.page_break_before {
            b.set("break-before", "page");
        }
        if ps.keep_with_next {
            b.set("break-after", "avoid");
        }
        if ps.keep_lines_together {
            b.set("break-inside", "avoid");
        }
        if ps.widow_orphan {
            b.set("orphans", "2");
            b.set("widows", "2");
        }

        // Vertical align within line
        match ps.vertical_align {
            ParaVerticalAlign::Top => b.set("vertical-align", "top"),
            ParaVerticalAlign::Center => b.set("vertical-align", "middle"),
            ParaVerticalAlign::Bottom => b.set("vertical-align", "bottom"),
            ParaVerticalAlign::Baseline => {}
        }

        // Auto spacing East Asian <-> Latin/Numbers (CSS Text 4)
        if ps.auto_space_ea_en || ps.auto_space_ea_num {
            b.set("text-autospace", "ideograph-alpha ideograph-numeric");
        }

        b
    }

    /// Compile a [`BorderFill`] (optionally enriched with [`RichBorderFill`]) into CSS declarations.
    pub fn compile_border_fill(
        &self,
        bf: &BorderFill,
        rich: Option<&RichBorderFill>,
    ) -> CssDeclarationBlock {
        let mut b = CssDeclarationBlock::new();

        // Check if all four edges are identical for compact shorthand
        if bf.top == bf.right && bf.right == bf.bottom && bf.bottom == bf.left {
            if let Some(val) = format_border_edge(bf.top) {
                b.set("border", val);
            }
        } else {
            if let Some(val) = format_border_edge(bf.top) {
                b.set("border-top", val);
            }
            if let Some(val) = format_border_edge(bf.right) {
                b.set("border-right", val);
            }
            if let Some(val) = format_border_edge(bf.bottom) {
                b.set("border-bottom", val);
            }
            if let Some(val) = format_border_edge(bf.left) {
                b.set("border-left", val);
            }
        }

        // Rich fill brush (gradients / hatches / solid / composite) or standard background_color
        if let Some(rbf) = rich {
            match &rbf.fill {
                FillBrush::Solid(sf) => {
                    if let Some(bg) = sf.background_color.or(bf.background_color) {
                        let mut col = String::with_capacity(8);
                        write_hex_color(&mut col, bg);
                        b.set("background-color", col);
                    }
                    if let Some(hatch) = sf.hatch_style {
                        let pat = sf.pattern_color.unwrap_or(ColorRef::BLACK);
                        b.set("background-image", hatch_to_css_gradient(hatch, pat));
                    }
                }
                FillBrush::Gradient(grad) => {
                    b.set("background-image", gradient_to_css(grad));
                }
                FillBrush::Composite {
                    solid, gradient, ..
                } => {
                    if let Some(sf) = solid
                        && let Some(bg) = sf.background_color
                    {
                        let mut col = String::with_capacity(8);
                        write_hex_color(&mut col, bg);
                        b.set("background-color", col);
                    }
                    if let Some(grad) = gradient {
                        b.set("background-image", gradient_to_css(grad));
                    }
                }
                FillBrush::None | FillBrush::Image(_) => {
                    if let Some(bg) = bf.background_color {
                        let mut col = String::with_capacity(8);
                        write_hex_color(&mut col, bg);
                        b.set("background-color", col);
                    }
                }
            }
            if rbf.shadow || rbf.three_d {
                b.set("box-shadow", "2px 2px 0 rgba(0, 0, 0, 0.22)");
            }
        } else if let Some(bg) = bf.background_color {
            let mut col = String::with_capacity(8);
            write_hex_color(&mut col, bg);
            b.set("background-color", col);
        }

        b
    }

    fn compile_border_fill_dark(&self, bf: &BorderFill) -> CssDeclarationBlock {
        let mut b = CssDeclarationBlock::new();

        if let Some(bg) = bf.background_color {
            let adapted = adapt_surface_for_dark_mode(bg, self.options.dark_surface);
            let mut col = String::with_capacity(8);
            write_hex_color(&mut col, adapted);
            b.set("background-color", col);
        }

        let has_any_border = !matches!(bf.top.kind, BorderLineKind::None)
            || !matches!(bf.right.kind, BorderLineKind::None)
            || !matches!(bf.bottom.kind, BorderLineKind::None)
            || !matches!(bf.left.kind, BorderLineKind::None);

        if has_any_border {
            if bf.top == bf.right && bf.right == bf.bottom && bf.bottom == bf.left {
                let adapted = adapt_border_for_dark_mode(bf.top.color, self.options.dark_surface);
                let mut col = String::with_capacity(8);
                write_hex_color(&mut col, adapted);
                b.set("border-color", col);
            } else {
                if !matches!(bf.top.kind, BorderLineKind::None) {
                    let mut col = String::with_capacity(8);
                    write_hex_color(
                        &mut col,
                        adapt_border_for_dark_mode(bf.top.color, self.options.dark_surface),
                    );
                    b.set("border-top-color", col);
                }
                if !matches!(bf.right.kind, BorderLineKind::None) {
                    let mut col = String::with_capacity(8);
                    write_hex_color(
                        &mut col,
                        adapt_border_for_dark_mode(bf.right.color, self.options.dark_surface),
                    );
                    b.set("border-right-color", col);
                }
                if !matches!(bf.bottom.kind, BorderLineKind::None) {
                    let mut col = String::with_capacity(8);
                    write_hex_color(
                        &mut col,
                        adapt_border_for_dark_mode(bf.bottom.color, self.options.dark_surface),
                    );
                    b.set("border-bottom-color", col);
                }
                if !matches!(bf.left.kind, BorderLineKind::None) {
                    let mut col = String::with_capacity(8);
                    write_hex_color(
                        &mut col,
                        adapt_border_for_dark_mode(bf.left.color, self.options.dark_surface),
                    );
                    b.set("border-left-color", col);
                }
            }
        }

        b
    }

    /// Compile a [`StyleDef`] into a combined semantic rule block.
    pub fn compile_style_def(&self, doc_info: &DocInfo, st: &StyleDef) -> CssDeclarationBlock {
        let ps = doc_info.para_shape(st.para_shape_id);
        let cs = doc_info.char_shape(st.char_shape_id);
        let mut combined = self.compile_para_shape(&ps);
        let char_block = self.compile_char_shape(doc_info, &cs);
        for (k, v) in char_block.iter() {
            combined.set(k, v);
        }
        combined
    }

    /// Compile complete CSS Paged Media Level 3 rules (`@page`, `:first`, `:left`, `:right`,
    /// `@top-center`, `@bottom-right`, `@footnote`, and per-section named `@page sec-N`).
    pub fn compile_paged_media(
        &self,
        doc: &Document,
        prefix: &str,
        section_page_names: &mut BTreeMap<usize, String>,
    ) -> String {
        let mut css = String::with_capacity(4096);
        css.push_str("/* CSS Paged Media Level 3 — Print & Paginated Margin Boxes */\n");

        let default_pd = PageDef::default();
        let first_sec = doc.sections.first();
        let base_pd = first_sec.map(|s| &s.page_def).unwrap_or(&default_pd);
        let (w_mm, h_mm, mt, mr, mb, ml, gutter) = page_def_metrics_mm(base_pd);

        let running_header_text = first_sec
            .and_then(|s| find_header_footer_text(&s.headers, ApplyPageTarget::Both))
            .or_else(|| {
                if !doc.summary.title.is_empty() {
                    Some(doc.summary.title.clone())
                } else {
                    None
                }
            })
            .unwrap_or_default();

        let running_footer_text = first_sec
            .and_then(|s| find_header_footer_text(&s.footers, ApplyPageTarget::Both))
            .unwrap_or_default();

        let counter_expr = self.options.page_number_format.css_counter_expr();

        // Base @page
        css.push_str("@page {\n  size: ");
        write_f2(&mut css, w_mm);
        css.push_str("mm ");
        write_f2(&mut css, h_mm);
        css.push_str("mm;\n  margin: ");
        write_f2(&mut css, mt);
        css.push_str("mm ");
        write_f2(&mut css, mr);
        css.push_str("mm ");
        write_f2(&mut css, mb);
        css.push_str("mm ");
        write_f2(&mut css, ml);
        css.push_str("mm;\n");

        // @top-center margin box
        css.push_str("  @top-center {\n");
        if running_header_text.is_empty() {
            css.push_str("    content: element(running-header);\n");
        } else {
            let _ = writeln!(
                css,
                "    content: \"{}\";",
                escape_css_string(&running_header_text)
            );
        }
        css.push_str("    font-size: 8.5pt;\n    color: #526071;\n    vertical-align: bottom;\n    padding-bottom: 3mm;\n  }\n");

        // @bottom-left running footer text if present
        if !running_footer_text.is_empty() {
            css.push_str("  @bottom-left {\n");
            let _ = writeln!(
                css,
                "    content: \"{}\";",
                escape_css_string(&running_footer_text)
            );
            css.push_str("    font-size: 8pt;\n    color: #526071;\n    vertical-align: top;\n    padding-top: 3mm;\n  }\n");
        } else {
            css.push_str("  @bottom-left {\n    content: element(running-footer);\n    font-size: 8pt;\n    color: #526071;\n  }\n");
        }

        // @bottom-right page counter
        css.push_str("  @bottom-right {\n");
        let _ = writeln!(css, "    content: {counter_expr};");
        css.push_str("    font-size: 8.5pt;\n    font-variant-numeric: tabular-nums;\n    color: #526071;\n    vertical-align: top;\n    padding-top: 3mm;\n  }\n");

        // @footnote area
        css.push_str("  @footnote {\n    border-top: 0.4pt solid #64748b;\n    padding-top: 2.5mm;\n    margin-top: 4mm;\n    max-height: 35%;\n  }\n}\n");

        // @page :first
        if self.options.suppress_first_page_header {
            css.push_str("@page :first {\n  @top-left { content: none; }\n  @top-center { content: none; }\n  @top-right { content: none; }\n}\n");
        } else {
            css.push_str("@page :first {\n  @bottom-center {\n");
            let _ = writeln!(css, "    content: {counter_expr};");
            css.push_str("  }\n}\n");
        }

        // @page :left (verso — mirrored binding gutter on right)
        let left_mr = mr + gutter;
        css.push_str("@page :left {\n  margin-left: ");
        write_f2(&mut css, ml);
        css.push_str("mm;\n  margin-right: ");
        write_f2(&mut css, left_mr);
        css.push_str("mm;\n  @top-left {\n    content: element(running-header-even, element(running-header));\n    font-size: 8.5pt;\n    color: #526071;\n  }\n  @bottom-left {\n");
        let _ = writeln!(css, "    content: {counter_expr};");
        css.push_str("    font-size: 8.5pt;\n    font-variant-numeric: tabular-nums;\n  }\n  @bottom-right { content: none; }\n}\n");

        // @page :right (recto — mirrored binding gutter on left)
        let right_ml = ml + gutter;
        css.push_str("@page :right {\n  margin-left: ");
        write_f2(&mut css, right_ml);
        css.push_str("mm;\n  margin-right: ");
        write_f2(&mut css, mr);
        css.push_str("mm;\n  @top-right {\n    content: element(running-header-odd, element(running-header));\n    font-size: 8.5pt;\n    color: #526071;\n  }\n  @bottom-right {\n");
        let _ = writeln!(css, "    content: {counter_expr};");
        css.push_str("    font-size: 8.5pt;\n    font-variant-numeric: tabular-nums;\n  }\n  @bottom-left { content: none; }\n}\n");

        // Running element helper classes
        let _ = writeln!(
            css,
            ".{prefix}-running-header {{ position: running(running-header); }}\n\
             .{prefix}-running-header-even {{ position: running(running-header-even); }}\n\
             .{prefix}-running-header-odd {{ position: running(running-header-odd); }}\n\
             .{prefix}-running-footer {{ position: running(running-footer); }}"
        );

        // Per-section named @page rules
        for (idx, sec) in doc.sections.iter().enumerate() {
            let page_name = format!("sec-{idx}");
            section_page_names.insert(idx, page_name.clone());
            let (sw, sh, smt, smr, smb, sml, _) = page_def_metrics_mm(&sec.page_def);
            let _ = write!(css, "@page {page_name} {{\n  size: ");
            write_f2(&mut css, sw);
            css.push_str("mm ");
            write_f2(&mut css, sh);
            css.push_str("mm;\n  margin: ");
            write_f2(&mut css, smt);
            css.push_str("mm ");
            write_f2(&mut css, smr);
            css.push_str("mm ");
            write_f2(&mut css, smb);
            css.push_str("mm ");
            write_f2(&mut css, sml);
            css.push_str("mm;\n");

            if let Some(sec_hdr) = find_header_footer_text(&sec.headers, ApplyPageTarget::Both) {
                let _ = writeln!(
                    css,
                    "  @top-center {{ content: \"{}\"; }}",
                    escape_css_string(&sec_hdr)
                );
            }
            if let Some(sec_ftr) = find_header_footer_text(&sec.footers, ApplyPageTarget::Both) {
                let _ = writeln!(
                    css,
                    "  @bottom-left {{ content: \"{}\"; }}",
                    escape_css_string(&sec_ftr)
                );
            }
            css.push_str("}\n");
        }

        css
    }

    /// Compile CSS Grid / Subgrid table layout rules with `border-collapse`, `rowspan`/`colspan`
    /// support, sticky headers, and responsive mobile reflow.
    pub fn compile_table_grid_css(&self, prefix: &str) -> String {
        let mut css = String::with_capacity(2800);
        let _ = writeln!(
            css,
            "/* CSS Grid / Subgrid & Accessible Table Layout */\n\
             .{prefix}-table-wrap {{\n\
               width: 100%;\n\
               overflow-x: auto;\n\
               margin: 1rem 0 1.25rem;\n\
               container-type: inline-size;\n\
               container-name: hwp-table-box;\n\
             }}\n\
             .{prefix}-table {{\n\
               width: 100%;\n\
               border-collapse: collapse;\n\
               border-spacing: 0;\n\
               table-layout: auto;\n\
               font-size: 0.94em;\n\
               background: var(--pub-surface);\n\
               color: var(--pub-ink);\n\
             }}\n\
             .{prefix}-table caption {{\n\
               caption-side: top;\n\
               text-align: left;\n\
               font-weight: 600;\n\
               margin-bottom: 0.45rem;\n\
               color: var(--pub-muted);\n\
             }}\n\
             .{prefix}-table th,\n\
             .{prefix}-table td {{\n\
               border: 1px solid var(--pub-border);\n\
               padding: 0.45rem 0.65rem;\n\
               vertical-align: middle;\n\
               overflow-wrap: break-word;\n\
             }}\n\
             .{prefix}-table thead th {{\n\
               background: var(--pub-surface-alt);\n\
               font-weight: 600;\n\
               text-align: center;\n\
               position: sticky;\n\
               top: 0;\n\
               z-index: 1;\n\
             }}\n\
             .{prefix}-table th[scope=\"row\"],\n\
             .{prefix}-table th[scope=\"rowgroup\"] {{\n\
               background: var(--pub-surface-alt);\n\
               font-weight: 600;\n\
               text-align: left;\n\
             }}\n\
             .{prefix}-table tbody tr:nth-child(even) td:not([class*=\"-bf-\"]) {{\n\
               background: var(--pub-zebra);\n\
             }}\n\
             .{prefix}-table [rowspan] {{\n\
               vertical-align: middle;\n\
             }}\n\
             .{prefix}-table [colspan] {{\n\
               text-align: center;\n\
             }}\n\
             /* CSS Grid / Subgrid Enhanced Grid Table Mode */\n\
             @supports (grid-template-columns: subgrid) {{\n\
               .{prefix}-table-grid {{\n\
                 display: grid;\n\
                 grid-template-columns: repeat(var(--hwp-cols, 1), minmax(0, 1fr));\n\
                 border-top: 1px solid var(--pub-border);\n\
                 border-left: 1px solid var(--pub-border);\n\
               }}\n\
               .{prefix}-table-grid > thead,\n\
               .{prefix}-table-grid > tbody,\n\
               .{prefix}-table-grid > tfoot,\n\
               .{prefix}-table-grid tr {{\n\
                 display: grid;\n\
                 grid-column: 1 / -1;\n\
                 grid-template-columns: subgrid;\n\
               }}\n\
               .{prefix}-table-grid th,\n\
               .{prefix}-table-grid td {{\n\
                 grid-column: span var(--cell-colspan, 1);\n\
                 grid-row: span var(--cell-rowspan, 1);\n\
                 border-top: none;\n\
                 border-left: none;\n\
                 border-right: 1px solid var(--pub-border);\n\
                 border-bottom: 1px solid var(--pub-border);\n\
               }}\n\
             }}\n\
             @container hwp-table-box (max-width: 560px) {{\n\
               .{prefix}-table-reflow thead {{ display: none; }}\n\
               .{prefix}-table-reflow tr {{\n\
                 display: block;\n\
                 margin-bottom: 0.75rem;\n\
                 border: 1px solid var(--pub-border);\n\
                 border-radius: 6px;\n\
               }}\n\
               .{prefix}-table-reflow td {{\n\
                 display: grid;\n\
                 grid-template-columns: minmax(7rem, 40%) 1fr;\n\
                 gap: 0.5rem;\n\
                 border: none;\n\
                 border-bottom: 1px solid var(--pub-border);\n\
                 text-align: left;\n\
               }}\n\
               .{prefix}-table-reflow td::before {{\n\
                 content: attr(data-label);\n\
                 font-weight: 600;\n\
                 color: var(--pub-muted);\n\
               }}\n\
             }}"
        );
        css
    }

    fn compile_dark_mode_css(&self, dark_overrides: &[(String, CssDeclarationBlock)]) -> String {
        let mut css = String::with_capacity(2048);
        let mut dark_surface_hex = String::with_capacity(8);
        write_hex_color(&mut dark_surface_hex, self.options.dark_surface);
        let mut dark_alt_hex = String::with_capacity(8);
        write_hex_color(&mut dark_alt_hex, self.options.dark_surface_alt);
        let mut dark_ink_hex = String::with_capacity(8);
        write_hex_color(&mut dark_ink_hex, DARK_MODE_INK);

        // Build inner dark-mode declaration string once and emit for both @media and [data-theme="dark"]
        let mut vars_body = String::with_capacity(512);
        let _ = writeln!(
            vars_body,
            "    --pub-stage: #090d16;\n\
                 --pub-surface: {dark_surface_hex};\n\
                 --pub-surface-alt: {dark_alt_hex};\n\
                 --pub-ink: {dark_ink_hex};\n\
                 --pub-muted: #a6b4c8;\n\
                 --pub-border: #334155;\n\
                 --pub-accent: #7cc0ff;\n\
                 --pub-accent-soft: #1c314e;\n\
                 --pub-zebra: rgba(255, 255, 255, 0.03);\n\
                 --pub-mark-bg: #6b4f00;\n\
                 --pub-mark-ink: #fff8db;\n\
                 --pub-shadow: 0 4px 20px rgba(0, 0, 0, 0.55);"
        );

        css.push_str("/* Automatic WCAG AA Dark Mode (HSL Luminance Inversion) */\n");
        css.push_str("@media (prefers-color-scheme: dark) {\n");
        css.push_str("  :root:not([data-theme=\"light\"]):not([data-theme=\"sepia\"]) {\n");
        css.push_str(&vars_body);
        css.push_str("  }\n");
        for (selector, block) in dark_overrides {
            let _ = writeln!(
                css,
                "  :root:not([data-theme=\"light\"]):not([data-theme=\"sepia\"]) {selector} {{"
            );
            for (prop, val) in block.iter() {
                let _ = writeln!(css, "    {prop}: {val};");
            }
            css.push_str("  }\n");
        }
        css.push_str("}\n");

        // Explicit [data-theme="dark"] override for interactive reader shell
        css.push_str(":root[data-theme=\"dark\"] {\n");
        css.push_str(&vars_body);
        css.push_str("}\n");
        for (selector, block) in dark_overrides {
            let _ = writeln!(css, ":root[data-theme=\"dark\"] {selector} {{");
            for (prop, val) in block.iter() {
                let _ = writeln!(css, "  {prop}: {val};");
            }
            css.push_str("}\n");
        }

        css
    }

    fn append_root_tokens(&self, css: &mut String) {
        let (base_font_size, base_line_height, measure_ch) = match self.options.typography_profile {
            TypographyProfile::KoreanDefault => ("16px", "1.75", "68ch"),
            TypographyProfile::Academic => ("15.5px", "1.80", "72ch"),
            TypographyProfile::Novel => ("17px", "1.88", "60ch"),
            TypographyProfile::CompactReport => ("14.5px", "1.58", "80ch"),
            TypographyProfile::AccessibilityLarge => ("19px", "1.92", "62ch"),
        };

        let _ = writeln!(
            css,
            ":root {{\n\
               color-scheme: light dark;\n\
               --pub-stage: #eef1f5;\n\
               --pub-surface: #ffffff;\n\
               --pub-surface-alt: #f3f6fa;\n\
               --pub-ink: #111827;\n\
               --pub-muted: #4b5563;\n\
               --pub-border: #cbd5e1;\n\
               --pub-accent: #1d4ed8;\n\
               --pub-accent-soft: #e8f0fe;\n\
               --pub-zebra: rgba(15, 23, 42, 0.025);\n\
               --pub-mark-bg: #fef08a;\n\
               --pub-mark-ink: #111827;\n\
               --pub-shadow: 0 3px 16px rgba(15, 23, 42, 0.09);\n\
               --pub-font-size: {base_font_size};\n\
               --pub-line-height: {base_line_height};\n\
               --pub-measure: {measure_ch};\n\
               --pub-font-serif: \"HCR Batang\", \"함초롬바탕\", \"Noto Serif KR\", \"Batang\", Georgia, serif;\n\
               --pub-font-sans: \"HCR Dotum\", \"함초롬돋움\", \"Pretendard\", \"Noto Sans KR\", \"Malgun Gothic\", system-ui, sans-serif;\n\
               --pub-font-mono: \"JetBrains Mono\", \"D2Coding\", ui-monospace, monospace;\n\
             }}"
        );
    }

    fn append_base_typography(&self, css: &mut String, prefix: &str) {
        css.push_str(
            "\n*, *::before, *::after { box-sizing: border-box; }\n\
             html { font-size: var(--pub-font-size); scroll-behavior: smooth; }\n\
             body {\n\
               margin: 0;\n\
               background: var(--pub-stage);\n\
               color: var(--pub-ink);\n\
               font-family: var(--pub-font-serif);\n\
               line-height: var(--pub-line-height);\n\
               text-rendering: optimizeLegibility;\n\
               -webkit-font-smoothing: antialiased;\n",
        );
        if self.options.include_korean_typography {
            css.push_str(
                "  word-break: keep-all;\n\
                 line-break: strict;\n\
                 hanging-punctuation: allow-end last;\n\
                 overflow-wrap: break-word;\n\
                 text-underline-offset: 0.18em;\n",
            );
        }
        css.push_str("}\n");

        let _ = writeln!(
            css,
            ".{prefix}-article {{\n\
               max-width: var(--pub-measure);\n\
               margin: 0 auto;\n\
               padding: clamp(1.25rem, 4vw, 2.75rem);\n\
               background: var(--pub-surface);\n\
               color: var(--pub-ink);\n\
             }}\n\
             .{prefix}-article h1, .{prefix}-article h2, .{prefix}-article h3,\n\
             .{prefix}-article h4, .{prefix}-article h5, .{prefix}-article h6 {{\n\
               font-family: var(--pub-font-sans);\n\
               line-height: 1.32;\n\
               margin-top: 1.5em;\n\
               margin-bottom: 0.55em;\n\
               break-after: avoid;\n\
             }}\n\
             .{prefix}-article p {{ margin: 0 0 0.65em; }}\n\
             .{prefix}-article a {{ color: var(--pub-accent); text-decoration-thickness: 1px; }}\n\
             .{prefix}-article a:focus-visible, button:focus-visible, input:focus-visible {{\n\
               outline: 2px solid var(--pub-accent);\n\
               outline-offset: 2px;\n\
             }}"
        );
    }

    fn append_utility_classes(&self, css: &mut String, prefix: &str) {
        let _ = writeln!(
            css,
            "\n/* Minimal Utility Classes */\n\
             .{prefix}-u-bold {{ font-weight: 700; }}\n\
             .{prefix}-u-italic {{ font-style: italic; }}\n\
             .{prefix}-u-center {{ text-align: center; }}\n\
             .{prefix}-u-right {{ text-align: right; }}\n\
             .{prefix}-u-justify {{ text-align: justify; }}\n\
             .{prefix}-u-nowrap {{ white-space: nowrap; }}\n\
             .{prefix}-u-break-page {{ break-before: page; page-break-before: always; }}\n\
             .{prefix}-u-break-col {{ break-before: column; }}\n\
             .{prefix}-u-sr-only {{\n\
               position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px;\n\
               overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0;\n\
             }}"
        );
    }

    fn append_section_layout_rules(
        &self,
        css: &mut String,
        doc: &Document,
        prefix: &str,
        section_page_names: &BTreeMap<usize, String>,
    ) {
        if doc.sections.is_empty() {
            return;
        }
        css.push_str("\n/* Per-Section Column, Direction & Named Page Rules */\n");
        for (idx, sec) in doc.sections.iter().enumerate() {
            let mut b = CssDeclarationBlock::new();
            if let Some(page_name) = section_page_names.get(&idx) {
                b.set("page", page_name.as_str());
            }
            if idx > 0 {
                b.set("break-before", "page");
            }
            append_column_def_decls(&mut b, &sec.column_def);
            match sec.vertical_mode {
                VerticalTextMode::Horizontal => {}
                VerticalTextMode::VerticalRotateLatin => {
                    b.set("writing-mode", "vertical-rl");
                    b.set("text-orientation", "mixed");
                }
                VerticalTextMode::VerticalUprightLatin => {
                    b.set("writing-mode", "vertical-rl");
                    b.set("text-orientation", "upright");
                }
            }
            if !b.is_empty() {
                write_css_rule(
                    css,
                    &format!(".{prefix}-sec-{idx}"),
                    &b,
                    self.options.minify,
                );
            }
        }
    }

    fn append_semantic_component_css(&self, css: &mut String, prefix: &str) {
        let _ = writeln!(
            css,
            "\n/* MathML, Figures, Footnotes, Ruby & TextBoxes */\n\
             .{prefix}-figure {{\n\
               margin: 1.15rem auto;\n\
               text-align: center;\n\
               break-inside: avoid;\n\
             }}\n\
             .{prefix}-figure img, .{prefix}-figure svg {{\n\
               max-width: 100%;\n\
               height: auto;\n\
             }}\n\
             .{prefix}-figcaption {{\n\
               margin-top: 0.4rem;\n\
               font-size: 0.88em;\n\
               color: var(--pub-muted);\n\
             }}\n\
             .{prefix}-math-block {{\n\
               display: block;\n\
               overflow-x: auto;\n\
               padding: 0.5rem 0;\n\
               text-align: center;\n\
             }}\n\
             .{prefix}-math-inline {{ display: inline; }}\n\
             .{prefix}-noteref {{\n\
               font-size: 0.78em;\n\
               vertical-align: super;\n\
               line-height: 0;\n\
               text-decoration: none;\n\
               padding: 0 0.15em;\n\
             }}\n\
             .{prefix}-footnotes {{\n\
               margin-top: 2.25rem;\n\
               padding-top: 1rem;\n\
               border-top: 1px solid var(--pub-border);\n\
               font-size: 0.88em;\n\
             }}\n\
             .{prefix}-footnote-item {{\n\
               margin: 0.45rem 0;\n\
               padding-left: 0.35rem;\n\
             }}\n\
             .{prefix}-backlink {{\n\
               margin-left: 0.35rem;\n\
               text-decoration: none;\n\
               font-weight: 600;\n\
             }}\n\
             .{prefix}-textbox {{\n\
               margin: 0.85rem 0;\n\
               padding: 0.75rem 1rem;\n\
               border: 1px solid var(--pub-border);\n\
               border-radius: 4px;\n\
               background: var(--pub-surface-alt);\n\
               break-inside: avoid;\n\
             }}\n\
             .{prefix}-pagebreak {{\n\
               display: block;\n\
               height: 0;\n\
               margin: 0;\n\
               border: none;\n\
             }}\n\
             ruby {{ ruby-align: center; }}\n\
             rt {{ font-size: 0.55em; color: var(--pub-muted); }}"
        );
    }
}

fn append_sepia_mode_css(css: &mut String) {
    let mut bg = String::with_capacity(8);
    write_hex_color(&mut bg, SEPIA_MODE_SURFACE);
    let mut ink = String::with_capacity(8);
    write_hex_color(&mut ink, SEPIA_MODE_INK);
    let _ = writeln!(
        css,
        "/* Warm Sepia Reading Theme */\n\
         :root[data-theme=\"sepia\"] {{\n\
           --pub-stage: #eae0cc;\n\
           --pub-surface: {bg};\n\
           --pub-surface-alt: #f0e6d2;\n\
           --pub-ink: {ink};\n\
           --pub-muted: #6c5940;\n\
           --pub-border: #cbbca0;\n\
           --pub-accent: #8b4513;\n\
           --pub-accent-soft: #efe0c6;\n\
           --pub-zebra: rgba(59, 47, 30, 0.035);\n\
           --pub-mark-bg: #f6d57a;\n\
           --pub-mark-ink: #2b1f0e;\n\
           --pub-shadow: 0 3px 16px rgba(59, 47, 30, 0.12);\n\
         }}"
    );
}

fn append_print_reset_css(css: &mut String, prefix: &str) {
    let _ = writeln!(
        css,
        "\n@media print {{\n\
           :root, :root[data-theme=\"dark\"], :root[data-theme=\"sepia\"] {{\n\
             --pub-stage: #ffffff;\n\
             --pub-surface: #ffffff;\n\
             --pub-surface-alt: #f5f7fa;\n\
             --pub-ink: #000000;\n\
             --pub-muted: #334155;\n\
             --pub-border: #64748b;\n\
             --pub-shadow: none;\n\
           }}\n\
           body {{ background: #ffffff !important; color: #000000 !important; }}\n\
           .{prefix}-article {{ max-width: none; padding: 0; box-shadow: none; }}\n\
         }}"
    );
}

fn append_font_face_rules(css: &mut String, fonts: &[EmbeddedFontAsset]) {
    css.push_str("\n/* Embedded @font-face Declarations */\n");
    for font in fonts {
        let format_hint = match font.media_type.as_str() {
            "font/woff2" => "woff2",
            "font/woff" => "woff",
            "font/otf" | "application/vnd.ms-opentype" => "opentype",
            _ => "truetype",
        };
        let _ = writeln!(
            css,
            "@font-face {{\n\
               font-family: \"{}\";\n\
               src: url(\"{}\") format(\"{format_hint}\");\n\
               font-weight: {};\n\
               font-style: {};\n\
               font-display: swap;\n\
             }}",
            escape_css_string(&font.family_name),
            escape_css_string(&font.css_url),
            escape_css_string(&font.weight),
            escape_css_string(&font.style),
        );
    }
}

fn append_column_def_decls(b: &mut CssDeclarationBlock, col_def: &ColumnDef) {
    if col_def.count > 1 {
        b.set("column-count", col_def.count.to_string());
        b.set("column-gap", fmt_mm(col_def.gap.to_mm().max(2.0)));
        if col_def.separator_line {
            b.set("column-rule", "1px solid var(--pub-border)");
        }
    }
}

fn write_css_rule(out: &mut String, selector: &str, block: &CssDeclarationBlock, minify: bool) {
    if minify {
        out.push_str(selector);
        out.push('{');
        block.write_css(out, true);
        out.push_str("}\n");
    } else {
        out.push_str(selector);
        out.push_str(" {\n");
        block.write_css(out, false);
        out.push_str("}\n");
    }
}

fn estimate_block_bytes(cls: &str, block: &CssDeclarationBlock) -> usize {
    let mut tmp = String::new();
    write_css_rule(&mut tmp, &format!(".{cls}"), block, false);
    tmp.len()
}

fn page_def_metrics_mm(pd: &PageDef) -> (f64, f64, f64, f64, f64, f64, f64) {
    let w = pd.effective_width().to_mm().max(50.0);
    let h = pd.effective_height().to_mm().max(50.0);
    let mt = (pd.margins.top.to_mm() + pd.header_margin.to_mm()).clamp(5.0, 90.0);
    let mr = pd.margins.right.to_mm().clamp(5.0, 90.0);
    let mb = (pd.margins.bottom.to_mm() + pd.footer_margin.to_mm()).clamp(5.0, 90.0);
    let ml = pd.margins.left.to_mm().clamp(5.0, 90.0);
    let gutter = pd.gutter.to_mm().clamp(0.0, 40.0);
    (w, h, mt, mr, mb, ml, gutter)
}

fn find_header_footer_text(
    items: &[crate::model::HeaderFooter],
    preferred: ApplyPageTarget,
) -> Option<String> {
    let target_item = items
        .iter()
        .find(|hf| hf.target == preferred)
        .or_else(|| items.first())?;
    let text = target_item
        .paragraphs
        .iter()
        .map(|p| p.plain_text())
        .filter(|s| !s.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

fn build_font_family_stack(ko_font: &str, latin_font: &str, fallback: &str) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(4);
    if !ko_font.trim().is_empty() {
        parts.push(format!("\"{}\"", escape_css_string(ko_font.trim())));
    }
    if !latin_font.trim().is_empty() && latin_font.trim() != ko_font.trim() {
        parts.push(format!("\"{}\"", escape_css_string(latin_font.trim())));
    }
    if !fallback.trim().is_empty() {
        parts.push(fallback.trim().to_string());
    } else {
        parts.push("\"Noto Serif KR\", serif".to_string());
    }
    parts.join(", ")
}

fn style_slug(st: &StyleDef) -> String {
    let src = if !st.english_name.trim().is_empty() {
        st.english_name.as_str()
    } else {
        st.name.as_str()
    };
    sanitize_css_ident(src, "style")
}

fn fmt_pt(pt: f64) -> String {
    let mut s = String::with_capacity(12);
    write_f2(&mut s, pt);
    s.push_str("pt");
    s
}

fn fmt_mm(mm: f64) -> String {
    let mut s = String::with_capacity(12);
    write_f2(&mut s, mm);
    s.push_str("mm");
    s
}

/// Format a [`BorderEdge`] into CSS `<width> <style> <color>`, or `None` when `BorderLineKind::None`.
pub fn format_border_edge(edge: BorderEdge) -> Option<String> {
    let css_style = border_line_kind_to_css(edge.kind)?;
    let raw_mm = edge.width.to_mm();
    // Double borders need at least 0.75mm (~2.8px) to display both strokes visibly in browsers.
    let min_mm = match edge.kind {
        BorderLineKind::DoubleSlim
        | BorderLineKind::SlimThick
        | BorderLineKind::ThickSlim
        | BorderLineKind::SlimThickSlim => 0.75,
        _ => 0.25,
    };
    let width_mm = raw_mm.max(min_mm);
    let mut out = String::with_capacity(28);
    write_f2(&mut out, width_mm);
    out.push_str("mm ");
    out.push_str(css_style);
    out.push(' ');
    write_hex_color(&mut out, edge.color);
    Some(out)
}

/// Map Hancom [`BorderLineKind`] to standard CSS3 `border-style`.
pub const fn border_line_kind_to_css(kind: BorderLineKind) -> Option<&'static str> {
    match kind {
        BorderLineKind::None => None,
        BorderLineKind::Solid => Some("solid"),
        BorderLineKind::Dash | BorderLineKind::LongDash | BorderLineKind::DashDot => Some("dashed"),
        BorderLineKind::Dot | BorderLineKind::CircleDot | BorderLineKind::DashDotDot => {
            Some("dotted")
        }
        BorderLineKind::DoubleSlim
        | BorderLineKind::SlimThick
        | BorderLineKind::ThickSlim
        | BorderLineKind::SlimThickSlim => Some("double"),
    }
}

const fn border_line_style_to_decoration(style: BorderLineStyle) -> &'static str {
    match style {
        BorderLineStyle::Dash | BorderLineStyle::LongDash | BorderLineStyle::DashDot => "dashed",
        BorderLineStyle::Dot | BorderLineStyle::CircleDot | BorderLineStyle::DashDotDot => "dotted",
        BorderLineStyle::DoubleSlim
        | BorderLineStyle::SlimThick
        | BorderLineStyle::ThickSlim
        | BorderLineStyle::SlimThickSlim => "double",
        BorderLineStyle::Wave | BorderLineStyle::DoubleWave => "wavy",
        _ => "solid",
    }
}

const fn sym_mark_to_css(mark: SymMark) -> Option<&'static str> {
    match mark {
        SymMark::None => None,
        SymMark::DotAbove | SymMark::DotAbove2 | SymMark::DotMiddle => Some("filled dot"),
        SymMark::RingAbove => Some("open circle"),
        SymMark::Caron => Some("\"ˇ\""),
        SymMark::Tilde => Some("\"~\""),
        SymMark::Colon => Some("\":\""),
        SymMark::Comma => Some("\",\""),
        SymMark::SesameFilled => Some("filled sesame"),
        SymMark::SesameOpen => Some("open sesame"),
    }
}

fn hatch_to_css_gradient(hatch: HatchStyle, pattern_color: ColorRef) -> String {
    let mut col = String::with_capacity(8);
    write_hex_color(&mut col, pattern_color);
    match hatch {
        HatchStyle::Horizontal => {
            format!("repeating-linear-gradient(0deg, {col} 0 1px, transparent 1px 6px)")
        }
        HatchStyle::Vertical => {
            format!("repeating-linear-gradient(90deg, {col} 0 1px, transparent 1px 6px)")
        }
        HatchStyle::BackSlash => {
            format!("repeating-linear-gradient(45deg, {col} 0 1px, transparent 1px 7px)")
        }
        HatchStyle::Slash => {
            format!("repeating-linear-gradient(-45deg, {col} 0 1px, transparent 1px 7px)")
        }
        HatchStyle::Cross => format!(
            "repeating-linear-gradient(0deg, {col} 0 1px, transparent 1px 6px), repeating-linear-gradient(90deg, {col} 0 1px, transparent 1px 6px)"
        ),
        HatchStyle::CrossDiagonal => format!(
            "repeating-linear-gradient(45deg, {col} 0 1px, transparent 1px 7px), repeating-linear-gradient(-45deg, {col} 0 1px, transparent 1px 7px)"
        ),
    }
}

fn gradient_to_css(grad: &crate::model::GradientFill) -> String {
    let mut stops = String::new();
    for (idx, color) in grad.colors.iter().enumerate() {
        if idx > 0 {
            stops.push_str(", ");
        }
        write_hex_color(&mut stops, *color);
        if let Some(&pos) = grad.positions.get(idx) {
            let _ = write!(stops, " {pos}%");
        }
    }
    if stops.is_empty() {
        stops.push_str("#ffffff, #e2e8f0");
    }
    match grad.kind {
        GradientKind::Linear => format!("linear-gradient({}deg, {stops})", grad.angle_deg),
        GradientKind::Radial => format!(
            "radial-gradient(circle at {}% {}%, {stops})",
            grad.center_x, grad.center_y
        ),
        GradientKind::Conical => format!(
            "conic-gradient(from {}deg at {}% {}%, {stops})",
            grad.angle_deg, grad.center_x, grad.center_y
        ),
        GradientKind::Square => format!(
            "radial-gradient(closest-side at {}% {}%, {stops})",
            grad.center_x, grad.center_y
        ),
    }
}

/// Prevent `</style>`, `<script>`, and HTML markup injection in user-supplied custom CSS.
///
/// Escapes `<` as `\3c ` whenever it starts an HTML tag, end tag, comment, or markup
/// declaration (`<` followed by `/`, `!`, `?`, or an ASCII letter), while preserving
/// valid CSS child combinators (`>`) and media-query range comparisons (`width < 600px`).
pub fn sanitize_embedded_css(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<'
            && bytes.get(i + 1).is_some_and(|&next| {
                next == b'/' || next == b'!' || next == b'?' || next.is_ascii_alphabetic()
            })
        {
            out.push_str(&raw[last..i]);
            out.push_str("\\3c ");
            last = i + 1;
        }
        i += 1;
    }
    out.push_str(&raw[last..]);
    out
}
