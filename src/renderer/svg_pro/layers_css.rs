//! Semantic CSS class compiler, print/dark-mode stylesheet builder, ARIA landmark
//! mapper, and interactive `<g>` layer attribute generator for SVG 2.0 Pro.
//!
//! Responsibilities:
//! - Frequency-aware CSS class extraction grouping repeated fill (`.f0`), stroke (`.s0`),
//!   and typography (`.t0`) declarations into a single compact `<style>` block.
//! - Print-ready `@page` and `@media print` stylesheet emission (`print-color-adjust: exact`,
//!   editor-only suppression, page sizing).
//! - Dark-mode CSS custom properties (`:root` + `@media (prefers-color-scheme: dark)`).
//! - Semantic `<g>` layer attributes: ARIA landmark `role` / `aria-label` / `aria-hidden`,
//!   interactive `data-para-id` / `data-table-cell` / `data-source-id` hooks, and accessible
//!   `<title>` / `<desc>` emission.

use super::defs_dedup::BrushRef;
use super::path_encoder::{
    MAX_PRECISION, SvgChunkSink, SvgChunkWriter, SvgStreamError, quantize_scaled,
    write_compact_hex_rgb, write_compact_number, write_xml_attr, write_xml_text,
};
use crate::paint::{
    FillRule, GroupMetadata, LineCap, LineJoin, PaintColor, PaintPlane, SemanticRole, StrokeStyle,
    TextSourceId,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Print CSS `@page` and `@media print` configuration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintCssConfig {
    /// Optional explicit `@page` width in millimeters (e.g., `210.0` for A4).
    pub page_width_mm: Option<f64>,
    /// Optional explicit `@page` height in millimeters (e.g., `297.0` for A4).
    pub page_height_mm: Option<f64>,
    /// `@page` margin in millimeters (default `0.0` so page viewBox fills sheet edge-to-edge).
    pub margin_mm: f64,
    /// Hide `[data-editor-only="true"]` elements when printing.
    pub hide_editor_only: bool,
    /// Enforce exact background/border colors in browsers (`print-color-adjust: exact`).
    pub exact_color_adjust: bool,
    /// Emit `break-after: page` on multi-page `.svg-page` wrappers.
    pub break_after_page: bool,
}

impl Default for PrintCssConfig {
    fn default() -> Self {
        Self {
            page_width_mm: None,
            page_height_mm: None,
            margin_mm: 0.0,
            hide_editor_only: true,
            exact_color_adjust: true,
            break_after_page: true,
        }
    }
}

/// Light & dark mode CSS custom property palette (`--svg-*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DarkModePalette {
    pub light_bg: String,
    pub light_fg: String,
    pub light_muted: String,
    pub light_border: String,
    pub light_accent: String,
    pub dark_bg: String,
    pub dark_fg: String,
    pub dark_muted: String,
    pub dark_border: String,
    pub dark_accent: String,
}

impl Default for DarkModePalette {
    fn default() -> Self {
        Self {
            light_bg: "#FFFFFF".to_string(),
            light_fg: "#111827".to_string(),
            light_muted: "#6B7280".to_string(),
            light_border: "#D1D5DB".to_string(),
            light_accent: "#2563EB".to_string(),
            dark_bg: "#111827".to_string(),
            dark_fg: "#F9FAFB".to_string(),
            dark_muted: "#9CA3AF".to_string(),
            dark_border: "#374151".to_string(),
            dark_accent: "#60A5FA".to_string(),
        }
    }
}

/// Configuration for [`CssStyleRegistry`] and stylesheet compilation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CssCompilerOptions {
    pub extract_classes: bool,
    /// Minimum occurrences required before promoting a style into `.fN`/`.sN`/`.tN`.
    pub min_uses: usize,
    pub minify: bool,
    pub precision: u8,
    pub include_print_css: bool,
    pub print_config: PrintCssConfig,
    pub dark_mode_vars: bool,
    pub dark_palette: DarkModePalette,
    pub emit_interactive_css: bool,
}

impl Default for CssCompilerOptions {
    fn default() -> Self {
        Self {
            extract_classes: true,
            min_uses: 2,
            minify: false,
            precision: 2,
            include_print_css: false,
            print_config: PrintCssConfig::default(),
            dark_mode_vars: false,
            dark_palette: DarkModePalette::default(),
            emit_interactive_css: false,
        }
    }
}

/// Canonical fill style key for `.fN` CSS class extraction.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FillPaintKey {
    None,
    Color(u8, u8, u8, u8),
    Url(String),
}

/// Complete deduplicatable fill declaration (`.f0`, `.f1`, ...).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FillStyleKey {
    pub paint: FillPaintKey,
    pub fill_rule: FillRuleKey,
}

/// `Ord`-implementing mirror of [`FillRule`] for `BTreeMap` keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FillRuleKey {
    NonZero,
    EvenOdd,
}

impl From<FillRule> for FillRuleKey {
    fn from(r: FillRule) -> Self {
        match r {
            FillRule::NonZero => Self::NonZero,
            FillRule::EvenOdd => Self::EvenOdd,
        }
    }
}

impl FillStyleKey {
    /// Construct a fill style key from a [`BrushRef`] and [`FillRule`].
    pub fn from_brush(brush: &BrushRef, fill_rule: FillRule) -> Self {
        let paint = match brush {
            BrushRef::None => FillPaintKey::None,
            BrushRef::Solid(c) => FillPaintKey::Color(c.r, c.g, c.b, c.a),
            BrushRef::DefUrl { def_id, .. } => FillPaintKey::Url(def_id.clone()),
        };
        Self {
            paint,
            fill_rule: FillRuleKey::from(fill_rule),
        }
    }

    /// Construct a solid fill style key with non-zero winding rule.
    pub const fn solid(color: PaintColor) -> Self {
        Self {
            paint: if color.a == 0 {
                FillPaintKey::None
            } else {
                FillPaintKey::Color(color.r, color.g, color.b, color.a)
            },
            fill_rule: FillRuleKey::NonZero,
        }
    }
}

/// `Ord`-implementing mirror of [`LineCap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LineCapKey {
    Butt,
    Round,
    Square,
}

impl From<LineCap> for LineCapKey {
    fn from(c: LineCap) -> Self {
        match c {
            LineCap::Butt => Self::Butt,
            LineCap::Round => Self::Round,
            LineCap::Square => Self::Square,
        }
    }
}

impl LineCapKey {
    pub const fn css_name(self) -> &'static str {
        match self {
            Self::Butt => "butt",
            Self::Round => "round",
            Self::Square => "square",
        }
    }
}

/// `Ord`-implementing mirror of [`LineJoin`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LineJoinKey {
    Miter,
    Round,
    Bevel,
}

impl From<LineJoin> for LineJoinKey {
    fn from(j: LineJoin) -> Self {
        match j {
            LineJoin::Miter => Self::Miter,
            LineJoin::Round => Self::Round,
            LineJoin::Bevel => Self::Bevel,
        }
    }
}

impl LineJoinKey {
    pub const fn css_name(self) -> &'static str {
        match self {
            Self::Miter => "miter",
            Self::Round => "round",
            Self::Bevel => "bevel",
        }
    }
}

/// Complete deduplicatable stroke declaration (`.s0`, `.s1`, ...).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrokeStyleKey {
    pub color: (u8, u8, u8, u8),
    /// Stroke width quantized to `precision` decimals.
    pub width_q: i64,
    pub cap: LineCapKey,
    pub join: LineJoinKey,
    pub miter_q: i64,
    pub dash_q: Vec<i64>,
    pub dash_offset_q: i64,
    pub include_fill_none: bool,
}

impl StrokeStyleKey {
    /// Construct a quantized stroke style key from [`StrokeStyle`] and [`PaintColor`].
    pub fn from_stroke(
        style: &StrokeStyle,
        color: PaintColor,
        precision: u8,
        include_fill_none: bool,
    ) -> Self {
        let p = precision.min(MAX_PRECISION);
        Self {
            color: (color.r, color.g, color.b, color.a),
            width_q: quantize_scaled(style.width.max(0.0), p).unwrap_or(100),
            cap: LineCapKey::from(style.cap),
            join: LineJoinKey::from(style.join),
            miter_q: quantize_scaled(style.miter_limit.max(1.0), 2).unwrap_or(400),
            dash_q: style
                .dash_array
                .iter()
                .map(|&d| quantize_scaled(d.max(0.0), p).unwrap_or(0))
                .collect(),
            dash_offset_q: quantize_scaled(style.dash_offset, p).unwrap_or(0),
            include_fill_none,
        }
    }
}

/// Complete deduplicatable text typography declaration (`.t0`, `.t1`, ...).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TextStyleKey {
    pub font_family: String,
    /// Font size in px quantized to `precision` decimals.
    pub font_size_q: i64,
    pub bold: bool,
    pub italic: bool,
    pub color: (u8, u8, u8, u8),
    /// Optional letter-spacing quantized to 2 decimals (`0` means omitted).
    pub letter_spacing_q: i64,
}

impl TextStyleKey {
    /// Construct a canonical typography key.
    pub fn new(
        font_family: &str,
        font_size_px: f64,
        bold: bool,
        italic: bool,
        color: PaintColor,
        letter_spacing_px: f64,
        precision: u8,
    ) -> Self {
        let p = precision.min(MAX_PRECISION);
        let fam = if font_family.trim().is_empty() {
            "sans-serif".to_string()
        } else {
            sanitize_css_font_family(font_family)
        };
        Self {
            font_family: fam,
            font_size_q: quantize_scaled(font_size_px.max(0.1), p).unwrap_or(1200),
            bold,
            italic,
            color: (color.r, color.g, color.b, color.a),
            letter_spacing_q: quantize_scaled(letter_spacing_px, 2).unwrap_or(0),
        }
    }
}

/// Compiled CSS rule entry (`selector`, `body`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledCssRule {
    pub class_name: String,
    pub declarations: String,
    pub use_count: usize,
}

/// Frequency-aware CSS class registry compiling repeated fill (`.fN`), stroke (`.sN`),
/// and typography (`.tN`) styles into compact `<style>` rules.
#[derive(Debug, Clone)]
pub struct CssStyleRegistry {
    options: CssCompilerOptions,
    fill_counts: BTreeMap<FillStyleKey, usize>,
    stroke_counts: BTreeMap<StrokeStyleKey, usize>,
    text_counts: BTreeMap<TextStyleKey, usize>,
    fill_classes: BTreeMap<FillStyleKey, String>,
    stroke_classes: BTreeMap<StrokeStyleKey, String>,
    text_classes: BTreeMap<TextStyleKey, String>,
    compiled_rules: Vec<CompiledCssRule>,
    finalized: bool,
}

impl Default for CssStyleRegistry {
    fn default() -> Self {
        Self::new(CssCompilerOptions::default())
    }
}

impl CssStyleRegistry {
    /// Create a new CSS style registry with explicit compiler options.
    pub fn new(options: CssCompilerOptions) -> Self {
        let precision = options.precision.min(MAX_PRECISION);
        Self {
            options: CssCompilerOptions {
                precision,
                ..options
            },
            fill_counts: BTreeMap::new(),
            stroke_counts: BTreeMap::new(),
            text_counts: BTreeMap::new(),
            fill_classes: BTreeMap::new(),
            stroke_classes: BTreeMap::new(),
            text_classes: BTreeMap::new(),
            compiled_rules: Vec::new(),
            finalized: false,
        }
    }

    /// Record one usage of a fill style during the pre-scan pass.
    pub fn record_fill(&mut self, key: FillStyleKey) {
        *self.fill_counts.entry(key).or_insert(0) += 1;
    }

    /// Record one usage of a stroke style during the pre-scan pass.
    pub fn record_stroke(&mut self, key: StrokeStyleKey) {
        *self.stroke_counts.entry(key).or_insert(0) += 1;
    }

    /// Record one usage of a text typography style during the pre-scan pass.
    pub fn record_text(&mut self, key: TextStyleKey) {
        *self.text_counts.entry(key).or_insert(0) += 1;
    }

    /// Promote all recorded styles with `count >= options.min_uses` into deterministic
    /// `.f0..`, `.s0..`, `.t0..` CSS classes.
    pub fn finalize(&mut self) {
        self.fill_classes.clear();
        self.stroke_classes.clear();
        self.text_classes.clear();
        self.compiled_rules.clear();
        self.finalized = true;

        if !self.options.extract_classes {
            return;
        }
        let threshold = self.options.min_uses.max(1);
        let p = self.options.precision;
        let minify = self.options.minify;

        let mut f_seq = 0usize;
        for (key, &count) in &self.fill_counts {
            if count >= threshold {
                let mut name = String::with_capacity(6);
                name.push('f');
                let _ = write!(name, "{f_seq}");
                f_seq += 1;
                let decl = format_fill_css_decl(key, minify);
                self.fill_classes.insert(key.clone(), name.clone());
                self.compiled_rules.push(CompiledCssRule {
                    class_name: name,
                    declarations: decl,
                    use_count: count,
                });
            }
        }

        let mut s_seq = 0usize;
        for (key, &count) in &self.stroke_counts {
            if count >= threshold {
                let mut name = String::with_capacity(6);
                name.push('s');
                let _ = write!(name, "{s_seq}");
                s_seq += 1;
                let decl = format_stroke_css_decl(key, p, minify);
                self.stroke_classes.insert(key.clone(), name.clone());
                self.compiled_rules.push(CompiledCssRule {
                    class_name: name,
                    declarations: decl,
                    use_count: count,
                });
            }
        }

        let mut t_seq = 0usize;
        for (key, &count) in &self.text_counts {
            if count >= threshold {
                let mut name = String::with_capacity(6);
                name.push('t');
                let _ = write!(name, "{t_seq}");
                t_seq += 1;
                let decl = format_text_css_decl(key, p, minify);
                self.text_classes.insert(key.clone(), name.clone());
                self.compiled_rules.push(CompiledCssRule {
                    class_name: name,
                    declarations: decl,
                    use_count: count,
                });
            }
        }
    }

    /// Look up the compiled CSS class name (`.fN` without leading dot) for a fill style.
    pub fn fill_class(&self, key: &FillStyleKey) -> Option<&str> {
        self.fill_classes.get(key).map(String::as_str)
    }

    /// Look up the compiled CSS class name (`.sN` without leading dot) for a stroke style.
    pub fn stroke_class(&self, key: &StrokeStyleKey) -> Option<&str> {
        self.stroke_classes.get(key).map(String::as_str)
    }

    /// Look up the compiled CSS class name (`.tN` without leading dot) for a text style.
    pub fn text_class(&self, key: &TextStyleKey) -> Option<&str> {
        self.text_classes.get(key).map(String::as_str)
    }

    /// Total number of extracted CSS classes (`.f*` + `.s*` + `.t*`).
    pub fn class_count(&self) -> usize {
        self.compiled_rules.len()
    }

    /// Returns `true` after [`Self::finalize`] has compiled class assignments.
    pub const fn is_finalized(&self) -> bool {
        self.finalized
    }

    /// Read-only slice of all compiled CSS class rules.
    pub fn compiled_rules(&self) -> &[CompiledCssRule] {
        &self.compiled_rules
    }

    /// Write either ` class="fN"` (if promoted) or inline ` fill="..."` attributes into `out`.
    pub fn write_fill_presentation(&self, key: &FillStyleKey, out: &mut String) {
        if let Some(cls) = self.fill_class(key) {
            out.push_str(" class=\"");
            out.push_str(cls);
            out.push('"');
            return;
        }
        write_inline_fill_attrs(key, self.options.minify, out);
    }

    /// Write either ` class="sN"` (if promoted) or inline ` fill="none" stroke="..."` attributes.
    pub fn write_stroke_presentation(&self, key: &StrokeStyleKey, out: &mut String) {
        if let Some(cls) = self.stroke_class(key) {
            out.push_str(" class=\"");
            out.push_str(cls);
            out.push('"');
            return;
        }
        write_inline_stroke_attrs(key, self.options.precision, self.options.minify, out);
    }

    /// Write combined fill + stroke presentation using merged `class="fN sM"` when both
    /// are promoted, or partial class + inline attributes otherwise.
    pub fn write_fill_and_stroke_presentation(
        &self,
        fill: Option<&FillStyleKey>,
        stroke: Option<&StrokeStyleKey>,
        out: &mut String,
    ) {
        let f_cls = fill.and_then(|k| self.fill_class(k));
        let s_cls = stroke.and_then(|k| self.stroke_class(k));
        match (f_cls, s_cls) {
            (Some(fc), Some(sc)) => {
                out.push_str(" class=\"");
                out.push_str(fc);
                out.push(' ');
                out.push_str(sc);
                out.push('"');
                return;
            }
            (Some(fc), None) => {
                out.push_str(" class=\"");
                out.push_str(fc);
                out.push('"');
                if let Some(sk) = stroke {
                    write_inline_stroke_attrs(sk, self.options.precision, self.options.minify, out);
                }
                return;
            }
            (None, Some(sc)) => {
                out.push_str(" class=\"");
                out.push_str(sc);
                out.push('"');
                if let Some(fk) = fill {
                    write_inline_fill_attrs(fk, self.options.minify, out);
                }
                return;
            }
            (None, None) => {}
        }
        if let Some(fk) = fill {
            write_inline_fill_attrs(fk, self.options.minify, out);
        } else {
            out.push_str(" fill=\"none\"");
        }
        if let Some(sk) = stroke {
            write_inline_stroke_attrs(sk, self.options.precision, self.options.minify, out);
        }
    }

    /// Write either ` class="tN"` (if promoted) or inline ` font-family="..." ...` attributes.
    pub fn write_text_presentation(&self, key: &TextStyleKey, out: &mut String) {
        if let Some(cls) = self.text_class(key) {
            out.push_str(" class=\"");
            out.push_str(cls);
            out.push('"');
            return;
        }
        write_inline_text_attrs(key, self.options.precision, self.options.minify, out);
    }

    /// Returns `true` if the compiled `<style>` element has any CSS rules to emit.
    pub fn has_stylesheet(&self) -> bool {
        !self.compiled_rules.is_empty()
            || self.options.include_print_css
            || self.options.dark_mode_vars
            || self.options.emit_interactive_css
    }

    /// Render the complete `<style>` block contents (excluding outer `<style>` tags).
    pub fn build_stylesheet_css(&self) -> String {
        let mut css = String::with_capacity(256 + self.compiled_rules.len() * 48);
        let nl = if self.options.minify { "" } else { "\n" };

        if self.options.dark_mode_vars {
            emit_dark_mode_css(&mut css, &self.options.dark_palette, self.options.minify);
            css.push_str(nl);
        }

        if self.options.emit_interactive_css {
            emit_interactive_css(&mut css, self.options.minify);
            css.push_str(nl);
        }

        for rule in &self.compiled_rules {
            css.push('.');
            css.push_str(&rule.class_name);
            css.push('{');
            css.push_str(&rule.declarations);
            css.push('}');
            css.push_str(nl);
        }

        if self.options.include_print_css {
            emit_print_css(&mut css, &self.options.print_config, self.options.minify);
            css.push_str(nl);
        }

        css
    }

    /// Stream the `<style>` element through [`SvgChunkWriter`] if non-empty.
    pub fn stream_style_element<S: SvgChunkSink + ?Sized>(
        &self,
        writer: &mut SvgChunkWriter<'_, S>,
        indent: usize,
    ) -> Result<(), SvgStreamError> {
        if !self.has_stylesheet() {
            return Ok(());
        }
        let css = self.build_stylesheet_css();
        if css.is_empty() {
            return Ok(());
        }
        if !self.options.minify && indent > 0 {
            writer.push_str(&" ".repeat(indent))?;
        }
        writer.push_str("<style>")?;
        if !self.options.minify {
            writer.push_char('\n')?;
        }
        // Escape any accidental XML-special characters so `<style>` is strictly XML 1.0 valid.
        writer.push_escaped_text(&css)?;
        if !self.options.minify && indent > 0 {
            writer.push_str(&" ".repeat(indent))?;
        }
        writer.push_str("</style>")?;
        if !self.options.minify {
            writer.push_char('\n')?;
        }
        Ok(())
    }
}

/// Emit `@page` and `@media print` stylesheet rules into `out`.
pub fn emit_print_css(out: &mut String, cfg: &PrintCssConfig, minify: bool) {
    let sep = if minify { "" } else { " " };
    let nl = if minify { "" } else { "\n" };

    out.push_str("@page{");
    if let (Some(w), Some(h)) = (cfg.page_width_mm, cfg.page_height_mm)
        && w.is_finite()
        && h.is_finite()
        && w > 0.0
        && h > 0.0
    {
        out.push_str("size:");
        write_compact_number(out, w, 2);
        out.push_str("mm ");
        write_compact_number(out, h, 2);
        out.push_str("mm;");
    }
    out.push_str("margin:");
    write_compact_number(out, cfg.margin_mm.max(0.0), 2);
    out.push_str("mm}");
    out.push_str(nl);

    out.push_str("@media print{");
    if cfg.exact_color_adjust {
        out.push_str("svg{print-color-adjust:exact;-webkit-print-color-adjust:exact}");
        out.push_str(sep);
    }
    if cfg.hide_editor_only {
        out.push_str("[data-editor-only=\"true\"]{display:none!important}");
        out.push_str(sep);
    }
    if cfg.break_after_page {
        out.push_str(".svg-page{break-after:page;page-break-after:always}");
    }
    out.push('}');
}

/// Emit `:root` and `@media (prefers-color-scheme: dark)` CSS custom properties into `out`.
pub fn emit_dark_mode_css(out: &mut String, pal: &DarkModePalette, minify: bool) {
    let nl = if minify { "" } else { "\n" };
    out.push_str(":root{--svg-bg:");
    out.push_str(&sanitize_css_value(&pal.light_bg));
    out.push_str(";--svg-fg:");
    out.push_str(&sanitize_css_value(&pal.light_fg));
    out.push_str(";--svg-muted:");
    out.push_str(&sanitize_css_value(&pal.light_muted));
    out.push_str(";--svg-border:");
    out.push_str(&sanitize_css_value(&pal.light_border));
    out.push_str(";--svg-accent:");
    out.push_str(&sanitize_css_value(&pal.light_accent));
    out.push('}');
    out.push_str(nl);

    out.push_str("@media (prefers-color-scheme:dark){:root{--svg-bg:");
    out.push_str(&sanitize_css_value(&pal.dark_bg));
    out.push_str(";--svg-fg:");
    out.push_str(&sanitize_css_value(&pal.dark_fg));
    out.push_str(";--svg-muted:");
    out.push_str(&sanitize_css_value(&pal.dark_muted));
    out.push_str(";--svg-border:");
    out.push_str(&sanitize_css_value(&pal.dark_border));
    out.push_str(";--svg-accent:");
    out.push_str(&sanitize_css_value(&pal.dark_accent));
    out.push_str("}}");
}

/// Emit lightweight interactive hover/selection CSS rules into `out`.
pub fn emit_interactive_css(out: &mut String, minify: bool) {
    let nl = if minify { "" } else { "\n" };
    out.push_str("text{user-select:text}");
    out.push_str(nl);
    out.push_str("[data-para-id]:hover{outline:1px dashed var(--svg-accent,#2563EB)}");
    out.push_str(nl);
    out.push_str("[data-table-cell]:hover{opacity:0.94}");
}

// ============================================================================
// Semantic `<g>` Layer & ARIA Landmark Attributes
// ============================================================================

/// ARIA landmark descriptor for a canonical [`PaintPlane`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneAriaDescriptor {
    pub data_plane: &'static str,
    pub aria_role: &'static str,
    pub aria_label: &'static str,
    pub aria_hidden: bool,
}

/// Map a Paint IR v2 [`PaintPlane`] to its canonical SVG `data-plane` and ARIA landmark metadata.
pub const fn plane_aria_descriptor(plane: PaintPlane) -> PlaneAriaDescriptor {
    match plane {
        PaintPlane::MasterBackground => PlaneAriaDescriptor {
            data_plane: "master-background",
            aria_role: "presentation",
            aria_label: "Page background",
            aria_hidden: true,
        },
        PaintPlane::FlowContent => PlaneAriaDescriptor {
            data_plane: "flow-content",
            aria_role: "main",
            aria_label: "Document body",
            aria_hidden: false,
        },
        PaintPlane::FloatOverlay => PlaneAriaDescriptor {
            data_plane: "float-overlay",
            aria_role: "complementary",
            aria_label: "Floating overlays",
            aria_hidden: false,
        },
        PaintPlane::PageForeground => PlaneAriaDescriptor {
            data_plane: "page-foreground",
            aria_role: "region",
            aria_label: "Page foreground",
            aria_hidden: false,
        },
    }
}

/// Semantic role mapping into WAI-ARIA `role`, `data-role`, and interactive attribute hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemanticRoleMapping {
    pub data_role: &'static str,
    pub aria_role: &'static str,
    pub aria_hidden: bool,
}

/// Map all 12 Paint IR v2 [`SemanticRole`] variants to WAI-ARIA + `data-role` descriptors.
pub const fn semantic_role_mapping(role: SemanticRole) -> SemanticRoleMapping {
    match role {
        SemanticRole::Table => SemanticRoleMapping {
            data_role: "table",
            aria_role: "table",
            aria_hidden: false,
        },
        SemanticRole::Cell => SemanticRoleMapping {
            data_role: "cell",
            aria_role: "cell",
            aria_hidden: false,
        },
        SemanticRole::Paragraph => SemanticRoleMapping {
            data_role: "paragraph",
            aria_role: "paragraph",
            aria_hidden: false,
        },
        SemanticRole::Shape => SemanticRoleMapping {
            data_role: "shape",
            aria_role: "img",
            aria_hidden: false,
        },
        SemanticRole::Equation => SemanticRoleMapping {
            data_role: "equation",
            aria_role: "math",
            aria_hidden: false,
        },
        SemanticRole::Chart => SemanticRoleMapping {
            data_role: "chart",
            aria_role: "figure",
            aria_hidden: false,
        },
        SemanticRole::Header => SemanticRoleMapping {
            data_role: "header",
            aria_role: "banner",
            aria_hidden: false,
        },
        SemanticRole::Footer => SemanticRoleMapping {
            data_role: "footer",
            aria_role: "contentinfo",
            aria_hidden: false,
        },
        SemanticRole::Footnote => SemanticRoleMapping {
            data_role: "footnote",
            aria_role: "note",
            aria_hidden: false,
        },
        SemanticRole::Watermark => SemanticRoleMapping {
            data_role: "watermark",
            aria_role: "presentation",
            aria_hidden: true,
        },
        SemanticRole::TrackChange => SemanticRoleMapping {
            data_role: "track-change",
            aria_role: "mark",
            aria_hidden: false,
        },
        SemanticRole::FormControl => SemanticRoleMapping {
            data_role: "form-control",
            aria_role: "group",
            aria_hidden: false,
        },
    }
}

/// Write opening `<g>` attributes for a canonical [`PaintPlane`].
pub fn write_plane_group_attrs(out: &mut String, plane: PaintPlane, emit_aria: bool) {
    let desc = plane_aria_descriptor(plane);
    out.push_str(" data-plane=\"");
    out.push_str(desc.data_plane);
    out.push('"');
    if emit_aria {
        out.push_str(" role=\"");
        out.push_str(desc.aria_role);
        out.push('"');
        if desc.aria_hidden {
            out.push_str(" aria-hidden=\"true\"");
        } else {
            out.push_str(" aria-label=\"");
            out.push_str(desc.aria_label);
            out.push('"');
        }
    }
}

/// Write semantic/ARIA/interactive attributes from [`GroupMetadata`] onto a `<g>` opening tag.
pub fn write_group_metadata_attrs(
    out: &mut String,
    meta: &GroupMetadata,
    emit_aria: bool,
    emit_interactive: bool,
) {
    if let Some(role) = meta.role {
        let map = semantic_role_mapping(role);
        out.push_str(" data-role=\"");
        out.push_str(map.data_role);
        out.push('"');
        if emit_aria {
            out.push_str(" role=\"");
            out.push_str(map.aria_role);
            out.push('"');
            if map.aria_hidden {
                out.push_str(" aria-hidden=\"true\"");
            }
        }
        if emit_interactive {
            match role {
                SemanticRole::Paragraph => {
                    let pid = meta.id.as_deref().unwrap_or("p");
                    out.push_str(" data-para-id=\"");
                    write_xml_attr(out, pid);
                    out.push('"');
                }
                SemanticRole::Cell => {
                    let cid = meta.id.as_deref().unwrap_or("c");
                    out.push_str(" data-table-cell=\"");
                    write_xml_attr(out, cid);
                    out.push('"');
                }
                _ => {}
            }
        }
    }
    if let Some(id) = &meta.id
        && !id.is_empty()
        && emit_interactive
        && !matches!(
            meta.role,
            Some(SemanticRole::Paragraph | SemanticRole::Cell)
        )
    {
        out.push_str(" data-node-id=\"");
        write_xml_attr(out, id);
        out.push('"');
    }
    if let Some(label) = &meta.label
        && !label.is_empty()
    {
        if emit_aria {
            out.push_str(" aria-label=\"");
            write_xml_attr(out, label);
            out.push('"');
        } else {
            out.push_str(" data-label=\"");
            write_xml_attr(out, label);
            out.push('"');
        }
    }
    if meta.editor_only {
        out.push_str(" data-editor-only=\"true\"");
    }
}

/// Write interactive source-mapping attribute for a [`TextSourceId`] on `<text>` elements.
pub fn write_text_source_attr(out: &mut String, source_id: Option<TextSourceId>, enabled: bool) {
    if enabled && let Some(sid) = source_id {
        out.push_str(" data-source-id=\"");
        let _ = write!(out, "{}", sid.0);
        out.push('"');
    }
}

/// Write accessible `<title>` and optional `<desc>` elements with deterministic IDs
/// matching root `aria-labelledby` / `aria-describedby`.
pub fn write_accessible_title_desc(
    out: &mut String,
    title_id: &str,
    title_text: &str,
    desc_id: Option<&str>,
    desc_text: Option<&str>,
    minify: bool,
    indent: usize,
) {
    let pad = if !minify && indent > 0 {
        " ".repeat(indent)
    } else {
        String::new()
    };
    out.push_str(&pad);
    out.push_str("<title id=\"");
    write_xml_attr(out, title_id);
    out.push_str("\">");
    write_xml_text(out, title_text);
    out.push_str("</title>");
    if !minify {
        out.push('\n');
    }
    if let (Some(did), Some(dtext)) = (desc_id, desc_text)
        && !dtext.is_empty()
    {
        out.push_str(&pad);
        out.push_str("<desc id=\"");
        write_xml_attr(out, did);
        out.push_str("\">");
        write_xml_text(out, dtext);
        out.push_str("</desc>");
        if !minify {
            out.push('\n');
        }
    }
}

// ============================================================================
// Internal Declaration & Inline Attribute Formatters
// ============================================================================

fn format_fill_css_decl(key: &FillStyleKey, minify: bool) -> String {
    let mut out = String::with_capacity(40);
    out.push_str("fill:");
    match &key.paint {
        FillPaintKey::None => out.push_str("none"),
        FillPaintKey::Color(r, g, b, a) => {
            write_compact_hex_rgb(&mut out, *r, *g, *b, minify);
            if *a < 255 {
                out.push_str(";fill-opacity:");
                write_compact_number(&mut out, f64::from(*a) / 255.0, 3);
            }
        }
        FillPaintKey::Url(id) => {
            out.push_str("url(#");
            out.push_str(id);
            out.push(')');
        }
    }
    if key.fill_rule == FillRuleKey::EvenOdd {
        out.push_str(";fill-rule:evenodd");
    }
    out
}

fn format_stroke_css_decl(key: &StrokeStyleKey, precision: u8, minify: bool) -> String {
    let mut out = String::with_capacity(72);
    if key.include_fill_none {
        out.push_str("fill:none;");
    }
    let (r, g, b, a) = key.color;
    out.push_str("stroke:");
    write_compact_hex_rgb(&mut out, r, g, b, minify);
    if a < 255 {
        out.push_str(";stroke-opacity:");
        write_compact_number(&mut out, f64::from(a) / 255.0, 3);
    }
    out.push_str(";stroke-width:");
    super::path_encoder::write_scaled_compact(&mut out, key.width_q, precision);
    if key.cap != LineCapKey::Butt {
        out.push_str(";stroke-linecap:");
        out.push_str(key.cap.css_name());
    }
    if key.join != LineJoinKey::Miter {
        out.push_str(";stroke-linejoin:");
        out.push_str(key.join.css_name());
    }
    if key.join == LineJoinKey::Miter && key.miter_q != 400 {
        out.push_str(";stroke-miterlimit:");
        super::path_encoder::write_scaled_compact(&mut out, key.miter_q, 2);
    }
    if !key.dash_q.is_empty() {
        out.push_str(";stroke-dasharray:");
        for (idx, &d) in key.dash_q.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            super::path_encoder::write_scaled_compact(&mut out, d, precision);
        }
        if key.dash_offset_q != 0 {
            out.push_str(";stroke-dashoffset:");
            super::path_encoder::write_scaled_compact(&mut out, key.dash_offset_q, precision);
        }
    }
    out
}

fn format_text_css_decl(key: &TextStyleKey, precision: u8, minify: bool) -> String {
    let mut out = String::with_capacity(80);
    out.push_str("font-family:");
    out.push_str(&key.font_family);
    out.push_str(";font-size:");
    super::path_encoder::write_scaled_compact(&mut out, key.font_size_q, precision);
    out.push_str("px");
    if key.bold {
        out.push_str(";font-weight:700");
    }
    if key.italic {
        out.push_str(";font-style:italic");
    }
    let (r, g, b, a) = key.color;
    out.push_str(";fill:");
    write_compact_hex_rgb(&mut out, r, g, b, minify);
    if a < 255 {
        out.push_str(";fill-opacity:");
        write_compact_number(&mut out, f64::from(a) / 255.0, 3);
    }
    if key.letter_spacing_q != 0 {
        out.push_str(";letter-spacing:");
        super::path_encoder::write_scaled_compact(&mut out, key.letter_spacing_q, 2);
        out.push_str("px");
    }
    out
}

fn write_inline_fill_attrs(key: &FillStyleKey, minify: bool, out: &mut String) {
    out.push_str(" fill=\"");
    match &key.paint {
        FillPaintKey::None => out.push_str("none\""),
        FillPaintKey::Color(r, g, b, a) => {
            write_compact_hex_rgb(out, *r, *g, *b, minify);
            out.push('"');
            if *a < 255 {
                out.push_str(" fill-opacity=\"");
                write_compact_number(out, f64::from(*a) / 255.0, 3);
                out.push('"');
            }
        }
        FillPaintKey::Url(id) => {
            out.push_str("url(#");
            out.push_str(id);
            out.push_str(")\"");
        }
    }
    if key.fill_rule == FillRuleKey::EvenOdd {
        out.push_str(" fill-rule=\"evenodd\"");
    }
}

fn write_inline_stroke_attrs(key: &StrokeStyleKey, precision: u8, minify: bool, out: &mut String) {
    if key.include_fill_none {
        out.push_str(" fill=\"none\"");
    }
    let (r, g, b, a) = key.color;
    out.push_str(" stroke=\"");
    write_compact_hex_rgb(out, r, g, b, minify);
    out.push('"');
    if a < 255 {
        out.push_str(" stroke-opacity=\"");
        write_compact_number(out, f64::from(a) / 255.0, 3);
        out.push('"');
    }
    out.push_str(" stroke-width=\"");
    super::path_encoder::write_scaled_compact(out, key.width_q, precision);
    out.push('"');
    if key.cap != LineCapKey::Butt {
        out.push_str(" stroke-linecap=\"");
        out.push_str(key.cap.css_name());
        out.push('"');
    }
    if key.join != LineJoinKey::Miter {
        out.push_str(" stroke-linejoin=\"");
        out.push_str(key.join.css_name());
        out.push('"');
    }
    if key.join == LineJoinKey::Miter && key.miter_q != 400 {
        out.push_str(" stroke-miterlimit=\"");
        super::path_encoder::write_scaled_compact(out, key.miter_q, 2);
        out.push('"');
    }
    if !key.dash_q.is_empty() {
        out.push_str(" stroke-dasharray=\"");
        for (idx, &d) in key.dash_q.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            super::path_encoder::write_scaled_compact(out, d, precision);
        }
        out.push('"');
        if key.dash_offset_q != 0 {
            out.push_str(" stroke-dashoffset=\"");
            super::path_encoder::write_scaled_compact(out, key.dash_offset_q, precision);
            out.push('"');
        }
    }
}

fn write_inline_text_attrs(key: &TextStyleKey, precision: u8, minify: bool, out: &mut String) {
    out.push_str(" font-family=\"");
    write_xml_attr(out, &key.font_family);
    out.push_str("\" font-size=\"");
    super::path_encoder::write_scaled_compact(out, key.font_size_q, precision);
    out.push('"');
    if key.bold {
        out.push_str(" font-weight=\"700\"");
    }
    if key.italic {
        out.push_str(" font-style=\"italic\"");
    }
    let (r, g, b, a) = key.color;
    out.push_str(" fill=\"");
    write_compact_hex_rgb(out, r, g, b, minify);
    out.push('"');
    if a < 255 {
        out.push_str(" fill-opacity=\"");
        write_compact_number(out, f64::from(a) / 255.0, 3);
        out.push('"');
    }
    if key.letter_spacing_q != 0 {
        out.push_str(" letter-spacing=\"");
        super::path_encoder::write_scaled_compact(out, key.letter_spacing_q, 2);
        out.push('"');
    }
}

fn sanitize_css_font_family(raw: &str) -> String {
    let mut clean = String::with_capacity(raw.len() + 2);
    let mut needs_quotes = false;
    for ch in raw.trim().chars() {
        if matches!(
            ch,
            ';' | '{' | '}' | '<' | '>' | '"' | '\'' | '\\' | '\n' | '\r'
        ) {
            continue;
        }
        if ch.is_whitespace() || !ch.is_ascii_alphanumeric() && ch != '-' && ch != '_' {
            needs_quotes = true;
        }
        clean.push(ch);
    }
    if clean.is_empty() {
        return "sans-serif".to_string();
    }
    if needs_quotes {
        let mut quoted = String::with_capacity(clean.len() + 2);
        quoted.push('\'');
        quoted.push_str(&clean);
        quoted.push('\'');
        quoted
    } else {
        clean
    }
}

fn sanitize_css_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if !matches!(ch, ';' | '{' | '}' | '<' | '>' | '\n' | '\r') {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "#000000".to_string()
    } else {
        out
    }
}
