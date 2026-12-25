//! Bit-Packed Style Inheritance Cascade Resolver & DocInfo Garbage Collector (Wave 13).
//!
//! Provides:
//! - [`ResolvedCharStyle`]: compact `Copy` bit-packed character style (`u64` flags + compact
//!   font/size/ratio/spacing/color fields)
//! - [`ResolvedParaStyle`]: compact `Copy` bit-packed paragraph style (`u64` flags + compact
//!   margins/indent/spacing/tab/border/heading fields)
//! - [`StyleCascade`]: resolves effective paragraph & character properties across Hancom's full
//!   inheritance hierarchy:
//!   `DefaultStyle` → `ParentStyle` chain (with cycle guard) → `StyleDef` → `ParaShape`
//!   → `CharShape` → `ScriptGroup` 7-script slot → [`DirectRunOverride`], backed by an O(1)
//!   packed-key cache `(style_id: u16, para_shape_id: u16, char_shape_id: u16, script: u8)`.
//! - [`compact_doc_info`]: removes unreferenced and duplicate `CharShape`, `ParaShape`, and
//!   `BorderFill` entries and remaps every ID cleanly across the entire [`Document`].

use crate::model::Document;
use crate::model::color::Color32;
use crate::model::docinfo::{
    Alignment, BorderFill, BreakLatinWord, BreakNonLatinWord, CharShape, DocInfo, DocInfoExt,
    HeadingKind, LineSpacingKind, OutlineType, ParaShape, ParaVerticalAlign, ScriptGroup,
    ShadowType, StyleDef, SymMark, UnderlineKind,
};
use crate::model::fills::BorderLineStyle;
use crate::model::paragraph::{Paragraph, Run, TextBoxObject};
use crate::model::table::{Table, TableCell};
use crate::model::visitor::{
    DocumentVisitor, StyleRemapper, VisitControl, walk_document, walk_document_mut,
};
use crate::units::{ColorRef, HwpUnit, Margins};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

// ── Bit-Packed Resolved Character Style ─────────────────────────────────────

/// Compact, zero-allocation, bit-packed effective character style for a specific [`ScriptGroup`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ResolvedCharStyle {
    /// Bit-packed character flags & small enums:
    /// - bit 0: `bold`
    /// - bit 1: `italic`
    /// - bit 2: `strikeout`
    /// - bit 3: `outline`
    /// - bit 4: `shadow`
    /// - bit 5: `emboss`
    /// - bit 6: `engrave`
    /// - bit 7: `superscript`
    /// - bit 8: `subscript`
    /// - bit 9: `use_font_space`
    /// - bit 10: `use_kerning`
    /// - bit 11: `has_shade_color`
    /// - bit 12: `has_border_fill`
    /// - bits 13..=14: `UnderlineKind` (2 bits)
    /// - bits 15..=17: `OutlineType` (3 bits)
    /// - bits 18..=19: `ShadowType` (2 bits)
    /// - bits 20..=23: `SymMark` (4 bits)
    /// - bits 24..=28: `underline_shape` (`BorderLineStyle`, 5 bits)
    /// - bits 29..=33: `strikeout_shape` (`BorderLineStyle`, 5 bits)
    /// - bits 34..=38: `overline_shape` (`BorderLineStyle`, 5 bits)
    /// - bits 39..=41: `ScriptGroup` (3 bits)
    pub flags: u64,
    /// Resolved font ID for the active script slot.
    pub font_id: u16,
    /// Optional character border-fill ID (valid when `has_border_fill()` is true).
    pub border_fill_id: u16,
    /// Base font size in `HwpUnit` (10 pt = 1000).
    pub base_size: HwpUnit,
    /// Effective font size after `rel_size` and super/subscript scaling (58%).
    pub effective_size: HwpUnit,
    /// Horizontal width scaling percentage (`50..=200`, default `100`).
    pub ratio: u8,
    /// Character spacing percentage (`-50..=50`, default `0`).
    pub spacing: i8,
    /// Per-script relative size percentage (`10..=250`, default `100`).
    pub rel_size: u8,
    /// Vertical baseline offset percentage (`-100..=100`, default `0`).
    pub char_offset: i8,
    pub shadow_offset_x: i8,
    pub shadow_offset_y: i8,
    pub text_color: Color32,
    pub shade_color: Color32,
    pub underline_color: Color32,
    pub strikeout_color: Color32,
    pub shadow_color: Color32,
}

impl ResolvedCharStyle {
    pub const FLAG_BOLD: u64 = 1 << 0;
    pub const FLAG_ITALIC: u64 = 1 << 1;
    pub const FLAG_STRIKEOUT: u64 = 1 << 2;
    pub const FLAG_OUTLINE: u64 = 1 << 3;
    pub const FLAG_SHADOW: u64 = 1 << 4;
    pub const FLAG_EMBOSS: u64 = 1 << 5;
    pub const FLAG_ENGRAVE: u64 = 1 << 6;
    pub const FLAG_SUPERSCRIPT: u64 = 1 << 7;
    pub const FLAG_SUBSCRIPT: u64 = 1 << 8;
    pub const FLAG_USE_FONT_SPACE: u64 = 1 << 9;
    pub const FLAG_USE_KERNING: u64 = 1 << 10;
    pub const FLAG_HAS_SHADE_COLOR: u64 = 1 << 11;
    pub const FLAG_HAS_BORDER_FILL: u64 = 1 << 12;

    const UNDERLINE_SHIFT: u32 = 13;
    const OUTLINE_TYPE_SHIFT: u32 = 15;
    const SHADOW_TYPE_SHIFT: u32 = 18;
    const SYM_MARK_SHIFT: u32 = 20;
    const UNDERLINE_SHAPE_SHIFT: u32 = 24;
    const STRIKEOUT_SHAPE_SHIFT: u32 = 29;
    const OVERLINE_SHAPE_SHIFT: u32 = 34;
    const SCRIPT_SHIFT: u32 = 39;

    /// Pack a resolved [`CharShape`] for a specific [`ScriptGroup`] into a compact [`ResolvedCharStyle`].
    pub fn from_char_shape(cs: &CharShape, script: ScriptGroup) -> Self {
        let mut flags = 0u64;
        if cs.bold {
            flags |= Self::FLAG_BOLD;
        }
        if cs.italic {
            flags |= Self::FLAG_ITALIC;
        }
        if cs.strikeout {
            flags |= Self::FLAG_STRIKEOUT;
        }
        if cs.outline || !matches!(cs.outline_type, OutlineType::None) {
            flags |= Self::FLAG_OUTLINE;
        }
        if cs.shadow || !matches!(cs.shadow_type, ShadowType::None) {
            flags |= Self::FLAG_SHADOW;
        }
        if cs.emboss {
            flags |= Self::FLAG_EMBOSS;
        }
        if cs.engrave {
            flags |= Self::FLAG_ENGRAVE;
        }
        if cs.superscript {
            flags |= Self::FLAG_SUPERSCRIPT;
        }
        if cs.subscript {
            flags |= Self::FLAG_SUBSCRIPT;
        }
        if cs.use_font_space {
            flags |= Self::FLAG_USE_FONT_SPACE;
        }
        if cs.use_kerning {
            flags |= Self::FLAG_USE_KERNING;
        }
        if cs.shade_color.is_some() {
            flags |= Self::FLAG_HAS_SHADE_COLOR;
        }
        if cs.border_fill_id.is_some() {
            flags |= Self::FLAG_HAS_BORDER_FILL;
        }

        let ul_bits: u64 = match cs.underline {
            UnderlineKind::None => 0,
            UnderlineKind::Bottom => 1,
            UnderlineKind::Center => 2,
            UnderlineKind::Top => 3,
        };
        flags |= ul_bits << Self::UNDERLINE_SHIFT;
        flags |= u64::from(cs.outline_type.to_hwp5() & 0x07) << Self::OUTLINE_TYPE_SHIFT;
        flags |= u64::from(cs.shadow_type.to_hwp5() & 0x03) << Self::SHADOW_TYPE_SHIFT;
        flags |= u64::from(cs.sym_mark.to_hwp5() & 0x0F) << Self::SYM_MARK_SHIFT;
        flags |= u64::from(cs.underline_shape.to_hwp5() & 0x1F) << Self::UNDERLINE_SHAPE_SHIFT;
        flags |= u64::from(cs.strikeout_shape.to_hwp5() & 0x1F) << Self::STRIKEOUT_SHAPE_SHIFT;
        flags |= u64::from(cs.overline_shape.to_hwp5() & 0x1F) << Self::OVERLINE_SHAPE_SHIFT;
        flags |= (script as u64 & 0x07) << Self::SCRIPT_SHIFT;

        let slot = script.index();
        // Honor legacy scalar ratio_percent / spacing_percent when per-script slot is still default.
        let ratio = if cs.ratios[slot] != 100 {
            cs.ratios[slot]
        } else if cs.ratio_percent != 100 {
            cs.ratio_percent.clamp(50, 200) as u8
        } else {
            100
        };
        let spacing = if cs.spacings[slot] != 0 {
            cs.spacings[slot]
        } else if cs.spacing_percent != 0 {
            cs.spacing_percent.clamp(-50, 50) as i8
        } else {
            0
        };
        let rel_size = cs.rel_sizes[slot];
        let char_offset = cs.char_offsets[slot];

        Self {
            flags,
            font_id: cs.font_ids[slot],
            border_fill_id: cs.border_fill_id.unwrap_or(0),
            base_size: cs.base_size,
            effective_size: cs.effective_size_for_script(script),
            ratio,
            spacing,
            rel_size,
            char_offset,
            shadow_offset_x: cs.shadow_offset_x,
            shadow_offset_y: cs.shadow_offset_y,
            text_color: Color32::from_color_ref(cs.text_color),
            shade_color: cs
                .shade_color
                .map(Color32::from_color_ref)
                .unwrap_or(Color32::TRANSPARENT),
            underline_color: Color32::from_color_ref(cs.underline_color),
            strikeout_color: Color32::from_color_ref(cs.strikeout_color),
            shadow_color: Color32::from_color_ref(cs.shadow_color),
        }
    }

    #[inline]
    pub const fn has_flag(self, mask: u64) -> bool {
        (self.flags & mask) != 0
    }

    #[inline]
    pub fn set_flag(&mut self, mask: u64, enabled: bool) {
        if enabled {
            self.flags |= mask;
        } else {
            self.flags &= !mask;
        }
    }

    #[inline]
    pub const fn is_bold(self) -> bool {
        self.has_flag(Self::FLAG_BOLD)
    }

    #[inline]
    pub const fn is_italic(self) -> bool {
        self.has_flag(Self::FLAG_ITALIC)
    }

    #[inline]
    pub const fn is_strikeout(self) -> bool {
        self.has_flag(Self::FLAG_STRIKEOUT)
    }

    #[inline]
    pub const fn is_outline(self) -> bool {
        self.has_flag(Self::FLAG_OUTLINE)
    }

    #[inline]
    pub const fn is_shadow(self) -> bool {
        self.has_flag(Self::FLAG_SHADOW)
    }

    #[inline]
    pub const fn is_emboss(self) -> bool {
        self.has_flag(Self::FLAG_EMBOSS)
    }

    #[inline]
    pub const fn is_engrave(self) -> bool {
        self.has_flag(Self::FLAG_ENGRAVE)
    }

    #[inline]
    pub const fn is_superscript(self) -> bool {
        self.has_flag(Self::FLAG_SUPERSCRIPT)
    }

    #[inline]
    pub const fn is_subscript(self) -> bool {
        self.has_flag(Self::FLAG_SUBSCRIPT)
    }

    #[inline]
    pub const fn use_font_space(self) -> bool {
        self.has_flag(Self::FLAG_USE_FONT_SPACE)
    }

    #[inline]
    pub const fn use_kerning(self) -> bool {
        self.has_flag(Self::FLAG_USE_KERNING)
    }

    #[inline]
    pub const fn underline(self) -> UnderlineKind {
        match (self.flags >> Self::UNDERLINE_SHIFT) & 0x03 {
            1 => UnderlineKind::Bottom,
            2 => UnderlineKind::Center,
            3 => UnderlineKind::Top,
            _ => UnderlineKind::None,
        }
    }

    #[inline]
    pub const fn outline_type(self) -> OutlineType {
        OutlineType::from_hwp5(((self.flags >> Self::OUTLINE_TYPE_SHIFT) & 0x07) as u8)
    }

    #[inline]
    pub const fn shadow_type(self) -> ShadowType {
        ShadowType::from_hwp5(((self.flags >> Self::SHADOW_TYPE_SHIFT) & 0x03) as u8)
    }

    #[inline]
    pub const fn sym_mark(self) -> SymMark {
        SymMark::from_hwp5(((self.flags >> Self::SYM_MARK_SHIFT) & 0x0F) as u8)
    }

    #[inline]
    pub const fn underline_shape(self) -> BorderLineStyle {
        BorderLineStyle::from_hwp5(((self.flags >> Self::UNDERLINE_SHAPE_SHIFT) & 0x1F) as u8)
    }

    #[inline]
    pub const fn strikeout_shape(self) -> BorderLineStyle {
        BorderLineStyle::from_hwp5(((self.flags >> Self::STRIKEOUT_SHAPE_SHIFT) & 0x1F) as u8)
    }

    #[inline]
    pub const fn overline_shape(self) -> BorderLineStyle {
        BorderLineStyle::from_hwp5(((self.flags >> Self::OVERLINE_SHAPE_SHIFT) & 0x1F) as u8)
    }

    #[inline]
    pub const fn script(self) -> ScriptGroup {
        match ScriptGroup::from_index(((self.flags >> Self::SCRIPT_SHIFT) & 0x07) as usize) {
            Some(s) => s,
            None => ScriptGroup::Hangul,
        }
    }

    #[inline]
    pub const fn shade_color_opt(self) -> Option<Color32> {
        if self.has_flag(Self::FLAG_HAS_SHADE_COLOR) {
            Some(self.shade_color)
        } else {
            None
        }
    }

    #[inline]
    pub const fn border_fill_id_opt(self) -> Option<u16> {
        if self.has_flag(Self::FLAG_HAS_BORDER_FILL) {
            Some(self.border_fill_id)
        } else {
            None
        }
    }

    /// Recompute `effective_size` from `base_size`, `rel_size`, and super/subscript bits.
    #[inline]
    pub fn recompute_effective_size(&mut self) {
        let rel = f64::from(self.rel_size.max(1)) / 100.0;
        let sub_sup = if self.is_superscript() || self.is_subscript() {
            0.58
        } else {
            1.0
        };
        self.effective_size =
            HwpUnit::new((f64::from(self.base_size.raw()) * rel * sub_sup).round() as i32);
    }

    /// Apply a [`DirectRunOverride`] on top of this resolved character style.
    pub fn apply_override(mut self, ov: &DirectRunOverride) -> Self {
        if let Some(b) = ov.bold {
            self.set_flag(Self::FLAG_BOLD, b);
        }
        if let Some(i) = ov.italic {
            self.set_flag(Self::FLAG_ITALIC, i);
        }
        if let Some(st) = ov.strikeout {
            self.set_flag(Self::FLAG_STRIKEOUT, st);
        }
        if let Some(ul) = ov.underline {
            let bits: u64 = match ul {
                UnderlineKind::None => 0,
                UnderlineKind::Bottom => 1,
                UnderlineKind::Center => 2,
                UnderlineKind::Top => 3,
            };
            self.flags =
                (self.flags & !(0x03 << Self::UNDERLINE_SHIFT)) | (bits << Self::UNDERLINE_SHIFT);
        }
        if let Some(sup) = ov.superscript {
            self.set_flag(Self::FLAG_SUPERSCRIPT, sup);
        }
        if let Some(sub) = ov.subscript {
            self.set_flag(Self::FLAG_SUBSCRIPT, sub);
        }
        if let Some(fid) = ov.font_id {
            self.font_id = fid;
        }
        if let Some(sz) = ov.base_size {
            self.base_size = sz;
        }
        if let Some(r) = ov.ratio {
            self.ratio = r;
        }
        if let Some(sp) = ov.spacing {
            self.spacing = sp;
        }
        if let Some(rs) = ov.rel_size {
            self.rel_size = rs;
        }
        if let Some(off) = ov.char_offset {
            self.char_offset = off;
        }
        if let Some(col) = ov.text_color {
            self.text_color = col;
        }
        if let Some(shade_opt) = ov.shade_color {
            match shade_opt {
                Some(sc) => {
                    self.set_flag(Self::FLAG_HAS_SHADE_COLOR, true);
                    self.shade_color = sc;
                }
                None => {
                    self.set_flag(Self::FLAG_HAS_SHADE_COLOR, false);
                    self.shade_color = Color32::TRANSPARENT;
                }
            }
        }
        if let Some(bf_opt) = ov.border_fill_id {
            match bf_opt {
                Some(bf) => {
                    self.set_flag(Self::FLAG_HAS_BORDER_FILL, true);
                    self.border_fill_id = bf;
                }
                None => {
                    self.set_flag(Self::FLAG_HAS_BORDER_FILL, false);
                    self.border_fill_id = 0;
                }
            }
        }
        if let Some(k) = ov.use_kerning {
            self.set_flag(Self::FLAG_USE_KERNING, k);
        }
        self.recompute_effective_size();
        self
    }
}

impl Default for ResolvedCharStyle {
    fn default() -> Self {
        Self::from_char_shape(&CharShape::default(), ScriptGroup::Hangul)
    }
}

/// Optional direct run-level property overrides applied as the final layer of the cascade.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DirectRunOverride {
    pub bold: Option<bool>,
    pub italic: Option<bool>,
    pub underline: Option<UnderlineKind>,
    pub strikeout: Option<bool>,
    pub superscript: Option<bool>,
    pub subscript: Option<bool>,
    pub font_id: Option<u16>,
    pub base_size: Option<HwpUnit>,
    pub ratio: Option<u8>,
    pub spacing: Option<i8>,
    pub rel_size: Option<u8>,
    pub char_offset: Option<i8>,
    pub text_color: Option<Color32>,
    pub shade_color: Option<Option<Color32>>,
    pub border_fill_id: Option<Option<u16>>,
    pub use_kerning: Option<bool>,
}

// ── Bit-Packed Resolved Paragraph Style ─────────────────────────────────────

/// Compact, zero-allocation, bit-packed effective paragraph style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedParaStyle {
    /// Bit-packed paragraph flags & enums:
    /// - bits 0..=2: `Alignment` (3 bits)
    /// - bits 3..=4: `LineSpacingKind` (2 bits)
    /// - bits 5..=6: `HeadingKind` (2 bits)
    /// - bits 7..=9: `heading_level` (3 bits)
    /// - bits 10..=11: `BreakLatinWord` (2 bits)
    /// - bit 12: `BreakNonLatinWord` (`0=Word, 1=Char`)
    /// - bits 13..=14: `ParaVerticalAlign` (2 bits)
    /// - bit 15: `keep_with_next`
    /// - bit 16: `keep_lines_together`
    /// - bit 17: `page_break_before`
    /// - bit 18: `widow_orphan`
    /// - bit 19: `auto_space_ea_en`
    /// - bit 20: `auto_space_ea_num`
    /// - bit 21: `snap_to_grid`
    /// - bit 22: `font_line_height`
    /// - bit 23: `single_line`
    /// - bit 24: `suppress_line_numbers`
    /// - bit 25: `border_connect`
    /// - bit 26: `border_ignore_margin`
    /// - bits 27..=33: `condense` (`0..=75`, 7 bits)
    pub flags: u64,
    pub margin_left: HwpUnit,
    pub margin_right: HwpUnit,
    pub indent: HwpUnit,
    pub space_before: HwpUnit,
    pub space_after: HwpUnit,
    pub line_spacing_value: i32,
    pub tab_def_id: u16,
    pub border_fill_id: u16,
    pub heading_id: u16,
    pub border_spacing: Margins,
}

impl std::hash::Hash for ResolvedParaStyle {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.flags.hash(state);
        self.margin_left.hash(state);
        self.margin_right.hash(state);
        self.indent.hash(state);
        self.space_before.hash(state);
        self.space_after.hash(state);
        self.line_spacing_value.hash(state);
        self.tab_def_id.hash(state);
        self.border_fill_id.hash(state);
        self.heading_id.hash(state);
        self.border_spacing.left.hash(state);
        self.border_spacing.right.hash(state);
        self.border_spacing.top.hash(state);
        self.border_spacing.bottom.hash(state);
    }
}

impl ResolvedParaStyle {
    const ALIGN_SHIFT: u32 = 0;
    const LINE_SPACING_SHIFT: u32 = 3;
    const HEADING_KIND_SHIFT: u32 = 5;
    const HEADING_LEVEL_SHIFT: u32 = 7;
    const BREAK_LATIN_SHIFT: u32 = 10;
    const BREAK_NON_LATIN_BIT: u64 = 1 << 12;
    const VERT_ALIGN_SHIFT: u32 = 13;

    pub const FLAG_KEEP_WITH_NEXT: u64 = 1 << 15;
    pub const FLAG_KEEP_LINES_TOGETHER: u64 = 1 << 16;
    pub const FLAG_PAGE_BREAK_BEFORE: u64 = 1 << 17;
    pub const FLAG_WIDOW_ORPHAN: u64 = 1 << 18;
    pub const FLAG_AUTO_SPACE_EA_EN: u64 = 1 << 19;
    pub const FLAG_AUTO_SPACE_EA_NUM: u64 = 1 << 20;
    pub const FLAG_SNAP_TO_GRID: u64 = 1 << 21;
    pub const FLAG_FONT_LINE_HEIGHT: u64 = 1 << 22;
    pub const FLAG_SINGLE_LINE: u64 = 1 << 23;
    pub const FLAG_SUPPRESS_LINE_NUMBERS: u64 = 1 << 24;
    pub const FLAG_BORDER_CONNECT: u64 = 1 << 25;
    pub const FLAG_BORDER_IGNORE_MARGIN: u64 = 1 << 26;

    const CONDENSE_SHIFT: u32 = 27;

    pub fn from_para_shape(ps: &ParaShape) -> Self {
        let mut flags = 0u64;
        let align_bits: u64 = match ps.alignment {
            Alignment::Justify => 0,
            Alignment::Left => 1,
            Alignment::Right => 2,
            Alignment::Center => 3,
            Alignment::Distribute => 4,
            Alignment::DistributeSpace => 5,
        };
        flags |= align_bits << Self::ALIGN_SHIFT;

        let lsk_bits: u64 = match ps.line_spacing_kind {
            LineSpacingKind::Percent => 0,
            LineSpacingKind::Fixed => 1,
            LineSpacingKind::BetweenLines => 2,
            LineSpacingKind::AtLeast => 3,
        };
        flags |= lsk_bits << Self::LINE_SPACING_SHIFT;

        let hk_bits: u64 = match ps.heading_kind {
            HeadingKind::None => 0,
            HeadingKind::Outline => 1,
            HeadingKind::Number => 2,
            HeadingKind::Bullet => 3,
        };
        flags |= hk_bits << Self::HEADING_KIND_SHIFT;
        flags |= u64::from(ps.heading_level & 0x07) << Self::HEADING_LEVEL_SHIFT;
        flags |= u64::from(ps.break_latin_word.to_hwp5() & 0x03) << Self::BREAK_LATIN_SHIFT;
        if ps.break_non_latin_word.to_hwp5_bit() {
            flags |= Self::BREAK_NON_LATIN_BIT;
        }
        flags |= u64::from(ps.vertical_align.to_hwp5() & 0x03) << Self::VERT_ALIGN_SHIFT;

        if ps.keep_with_next {
            flags |= Self::FLAG_KEEP_WITH_NEXT;
        }
        if ps.keep_lines_together {
            flags |= Self::FLAG_KEEP_LINES_TOGETHER;
        }
        if ps.page_break_before {
            flags |= Self::FLAG_PAGE_BREAK_BEFORE;
        }
        if ps.widow_orphan {
            flags |= Self::FLAG_WIDOW_ORPHAN;
        }
        if ps.auto_space_ea_en {
            flags |= Self::FLAG_AUTO_SPACE_EA_EN;
        }
        if ps.auto_space_ea_num {
            flags |= Self::FLAG_AUTO_SPACE_EA_NUM;
        }
        if ps.snap_to_grid {
            flags |= Self::FLAG_SNAP_TO_GRID;
        }
        if ps.font_line_height {
            flags |= Self::FLAG_FONT_LINE_HEIGHT;
        }
        if ps.single_line {
            flags |= Self::FLAG_SINGLE_LINE;
        }
        if ps.suppress_line_numbers {
            flags |= Self::FLAG_SUPPRESS_LINE_NUMBERS;
        }
        if ps.border_connect {
            flags |= Self::FLAG_BORDER_CONNECT;
        }
        if ps.border_ignore_margin {
            flags |= Self::FLAG_BORDER_IGNORE_MARGIN;
        }
        flags |= u64::from(ps.condense.min(75) & 0x7F) << Self::CONDENSE_SHIFT;

        Self {
            flags,
            margin_left: ps.margin_left,
            margin_right: ps.margin_right,
            indent: ps.indent,
            space_before: ps.space_before,
            space_after: ps.space_after,
            line_spacing_value: ps.line_spacing_value,
            tab_def_id: ps.tab_def_id,
            border_fill_id: ps.border_fill_id,
            heading_id: ps.heading_id,
            border_spacing: ps.border_spacing,
        }
    }

    #[inline]
    pub const fn has_flag(self, mask: u64) -> bool {
        (self.flags & mask) != 0
    }

    #[inline]
    pub const fn alignment(self) -> Alignment {
        match (self.flags >> Self::ALIGN_SHIFT) & 0x07 {
            1 => Alignment::Left,
            2 => Alignment::Right,
            3 => Alignment::Center,
            4 => Alignment::Distribute,
            5 => Alignment::DistributeSpace,
            _ => Alignment::Justify,
        }
    }

    #[inline]
    pub const fn line_spacing_kind(self) -> LineSpacingKind {
        match (self.flags >> Self::LINE_SPACING_SHIFT) & 0x03 {
            1 => LineSpacingKind::Fixed,
            2 => LineSpacingKind::BetweenLines,
            3 => LineSpacingKind::AtLeast,
            _ => LineSpacingKind::Percent,
        }
    }

    #[inline]
    pub const fn heading_kind(self) -> HeadingKind {
        match (self.flags >> Self::HEADING_KIND_SHIFT) & 0x03 {
            1 => HeadingKind::Outline,
            2 => HeadingKind::Number,
            3 => HeadingKind::Bullet,
            _ => HeadingKind::None,
        }
    }

    #[inline]
    pub const fn heading_level(self) -> u8 {
        ((self.flags >> Self::HEADING_LEVEL_SHIFT) & 0x07) as u8
    }

    #[inline]
    pub const fn break_latin_word(self) -> BreakLatinWord {
        BreakLatinWord::from_hwp5(((self.flags >> Self::BREAK_LATIN_SHIFT) & 0x03) as u8)
    }

    #[inline]
    pub const fn break_non_latin_word(self) -> BreakNonLatinWord {
        BreakNonLatinWord::from_hwp5_bit((self.flags & Self::BREAK_NON_LATIN_BIT) != 0)
    }

    #[inline]
    pub const fn vertical_align(self) -> ParaVerticalAlign {
        ParaVerticalAlign::from_hwp5(((self.flags >> Self::VERT_ALIGN_SHIFT) & 0x03) as u8)
    }

    #[inline]
    pub const fn condense(self) -> u8 {
        ((self.flags >> Self::CONDENSE_SHIFT) & 0x7F) as u8
    }
}

impl Default for ResolvedParaStyle {
    fn default() -> Self {
        Self::from_para_shape(&ParaShape::default())
    }
}

// ── Packed O(1) Cache Key & Resolved Pair ───────────────────────────────────

/// Compact 64-bit cache key packing `(style_id: u16, para_shape_id: u16, char_shape_id: u16, script: u8)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CascadeKey {
    pub style_id: u16,
    pub para_shape_id: u16,
    pub char_shape_id: u16,
    pub script: u8,
}

impl CascadeKey {
    #[inline]
    pub const fn new(
        style_id: u16,
        para_shape_id: u16,
        char_shape_id: u16,
        script: ScriptGroup,
    ) -> Self {
        Self {
            style_id,
            para_shape_id,
            char_shape_id,
            script: script as u8,
        }
    }

    #[inline]
    pub const fn pack(self) -> u64 {
        (self.style_id as u64)
            | ((self.para_shape_id as u64) << 16)
            | ((self.char_shape_id as u64) << 32)
            | ((self.script as u64) << 48)
    }
}

/// Combined resolved paragraph + character styles returned from [`StyleCascade::resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ResolvedStylePair {
    pub para: ResolvedParaStyle,
    pub char_style: ResolvedCharStyle,
}

/// Result of resolving a style's ancestor inheritance chain with cycle detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyleChain {
    /// Ordered root-to-leaf sequence of style IDs (e.g., `[0, 1, 2]`).
    pub chain: Vec<u16>,
    /// `true` if a cycle (e.g. `A -> B -> A` or `A -> A`) was encountered and safely broken.
    pub cycle_detected: bool,
}

// ── StyleCascade Engine ─────────────────────────────────────────────────────

/// Full Hancom style inheritance & cascade resolver with cycle protection and O(1) cache.
///
/// Resolution order (lowest to highest precedence):
/// 1. `DefaultStyle` (`CharShape::default()` / `ParaShape::default()` + style `0` if defined)
/// 2. `ParentStyle` ancestor chain (root → parent, guarded against cycles)
/// 3. Target `StyleDef` (`style_id`)
/// 4. Explicit paragraph `ParaShape` (`para_shape_id`)
/// 5. Explicit run `CharShape` (`char_shape_id`)
/// 6. Active [`ScriptGroup`] 7-script slot (`font_ids`, `ratios`, `spacings`, `rel_sizes`, `char_offsets`)
/// 7. Optional [`DirectRunOverride`]
pub struct StyleCascade<'a> {
    doc_info: &'a DocInfo,
    doc_info_ext: Option<&'a DocInfoExt>,
    /// Explicit parent style links (`child_style_id -> parent_style_id`).
    parent_map: HashMap<u16, u16>,
    /// Whether non-zero styles implicitly inherit from style `0` (`Normal` / `바탕글`) when no explicit parent is set.
    implicit_normal_parent: bool,
    /// Optional per-style direct character overrides layered atop that style's `CharShape`.
    style_char_overrides: HashMap<u16, DirectRunOverride>,
    /// O(1) cache keyed by packed `(style_id, para_shape_id, char_shape_id, script)`.
    cache: HashMap<u64, ResolvedStylePair>,
    cache_hits: usize,
    cache_misses: usize,
}

impl<'a> StyleCascade<'a> {
    pub const MAX_INHERITANCE_DEPTH: usize = 64;

    pub fn new(doc_info: &'a DocInfo) -> Self {
        Self {
            doc_info,
            doc_info_ext: None,
            parent_map: HashMap::new(),
            implicit_normal_parent: true,
            style_char_overrides: HashMap::new(),
            cache: HashMap::new(),
            cache_hits: 0,
            cache_misses: 0,
        }
    }

    /// Attach lossless [`DocInfoExt`] for 7-script font bucket name resolution.
    pub fn with_doc_info_ext(mut self, ext: &'a DocInfoExt) -> Self {
        self.doc_info_ext = Some(ext);
        self
    }

    /// Control whether styles without an explicit parent implicitly inherit from style `0`.
    pub fn set_implicit_normal_parent(&mut self, enabled: bool) {
        self.implicit_normal_parent = enabled;
        self.cache.clear();
    }

    /// Register a parent link `child_style_id -> parent_style_id` (invalidates cache).
    pub fn set_parent(&mut self, child_style_id: u16, parent_style_id: u16) {
        self.parent_map.insert(child_style_id, parent_style_id);
        self.cache.clear();
    }

    /// Remove an explicit parent link for `child_style_id` (invalidates cache).
    pub fn clear_parent(&mut self, child_style_id: u16) {
        self.parent_map.remove(&child_style_id);
        self.cache.clear();
    }

    /// Register an optional character-level override on a specific style ID.
    pub fn set_style_char_override(&mut self, style_id: u16, ov: DirectRunOverride) {
        self.style_char_overrides.insert(style_id, ov);
        self.cache.clear();
    }

    /// Resolve the root-to-leaf ancestor chain for `style_id` with full cycle protection.
    pub fn resolve_style_chain(&self, style_id: u16) -> StyleChain {
        let mut rev_chain: Vec<u16> = Vec::with_capacity(8);
        let mut visited: HashSet<u16> = HashSet::with_capacity(8);
        let mut cycle_detected = false;

        let mut cur = style_id;
        for _ in 0..Self::MAX_INHERITANCE_DEPTH {
            if !visited.insert(cur) {
                cycle_detected = true;
                break;
            }
            rev_chain.push(cur);

            let next_parent = if let Some(&p) = self.parent_map.get(&cur) {
                Some(p)
            } else if self.implicit_normal_parent && cur != 0 && self.find_style(0).is_some() {
                Some(0)
            } else {
                None
            };

            match next_parent {
                Some(p) => cur = p,
                None => break,
            }
        }

        rev_chain.reverse();
        StyleChain {
            chain: rev_chain,
            cycle_detected,
        }
    }

    /// Resolve both paragraph and character styles via O(1) cache lookup.
    pub fn resolve(
        &mut self,
        style_id: u16,
        para_shape_id: u16,
        char_shape_id: u16,
        script: ScriptGroup,
    ) -> ResolvedStylePair {
        let packed = CascadeKey::new(style_id, para_shape_id, char_shape_id, script).pack();
        if let Some(&cached) = self.cache.get(&packed) {
            self.cache_hits += 1;
            return cached;
        }
        self.cache_misses += 1;
        let computed = self.compute_uncached(style_id, para_shape_id, char_shape_id, script);
        self.cache.insert(packed, computed);
        computed
    }

    /// Resolve effective [`ResolvedCharStyle`] for `(style_id, para_shape_id, char_shape_id, script)`.
    #[inline]
    pub fn resolve_char(
        &mut self,
        style_id: u16,
        para_shape_id: u16,
        char_shape_id: u16,
        script: ScriptGroup,
    ) -> ResolvedCharStyle {
        self.resolve(style_id, para_shape_id, char_shape_id, script)
            .char_style
    }

    /// Resolve effective [`ResolvedParaStyle`] for `(style_id, para_shape_id)`.
    #[inline]
    pub fn resolve_para(&mut self, style_id: u16, para_shape_id: u16) -> ResolvedParaStyle {
        self.resolve(style_id, para_shape_id, 0, ScriptGroup::Hangul)
            .para
    }

    /// Resolve effective [`ResolvedCharStyle`] for a concrete Unicode character using [`ScriptGroup::classify_char`].
    #[inline]
    pub fn resolve_for_char(
        &mut self,
        style_id: u16,
        para_shape_id: u16,
        char_shape_id: u16,
        ch: char,
    ) -> ResolvedCharStyle {
        let script = ScriptGroup::classify_char(ch);
        self.resolve_char(style_id, para_shape_id, char_shape_id, script)
    }

    /// Resolve effective [`ResolvedCharStyle`] and apply a [`DirectRunOverride`] on top.
    #[inline]
    pub fn resolve_char_with_override(
        &mut self,
        style_id: u16,
        para_shape_id: u16,
        char_shape_id: u16,
        script: ScriptGroup,
        direct_override: &DirectRunOverride,
    ) -> ResolvedCharStyle {
        self.resolve_char(style_id, para_shape_id, char_shape_id, script)
            .apply_override(direct_override)
    }

    /// Resolve the human-readable font face name for a [`ResolvedCharStyle`].
    pub fn resolve_font_name(&self, style: ResolvedCharStyle) -> &str {
        if let Some(ext) = self.doc_info_ext
            && let Some(face) = ext.fonts_by_script.get(style.script(), style.font_id)
        {
            return face.name.as_str();
        }
        self.doc_info.font_name(style.font_id)
    }

    #[inline]
    pub fn cache_hits(&self) -> usize {
        self.cache_hits
    }

    #[inline]
    pub fn cache_misses(&self) -> usize {
        self.cache_misses
    }

    #[inline]
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    #[inline]
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    fn find_style(&self, id: u16) -> Option<&StyleDef> {
        self.doc_info
            .styles
            .iter()
            .find(|s| s.id == id)
            .or_else(|| self.doc_info.styles.get(id as usize))
    }

    fn compute_uncached(
        &self,
        style_id: u16,
        para_shape_id: u16,
        char_shape_id: u16,
        script: ScriptGroup,
    ) -> ResolvedStylePair {
        let ps_base_default = ParaShape::default();
        let cs_base_default = CharShape::default();

        // 1. Start from DefaultStyle
        let mut eff_ps = ps_base_default.clone();
        let mut eff_cs = cs_base_default.clone();

        // 2 & 3. Walk ParentStyle chain -> target StyleDef (root-to-leaf)
        let chain = self.resolve_style_chain(style_id);
        let mut style_ov_chain: Vec<&DirectRunOverride> = Vec::new();
        for &sid in &chain.chain {
            if let Some(st) = self.find_style(sid) {
                let st_ps = self.doc_info.para_shape(st.para_shape_id);
                overlay_para_shape(&mut eff_ps, &st_ps, &ps_base_default);
                let st_cs = self.doc_info.char_shape(st.char_shape_id);
                overlay_char_shape(&mut eff_cs, &st_cs, &cs_base_default);
            }
            if let Some(ov) = self.style_char_overrides.get(&sid) {
                style_ov_chain.push(ov);
            }
        }

        // 4. Overlay explicit paragraph ParaShape (when non-zero or when style didn't set one)
        if para_shape_id != 0 {
            let direct_ps = self.doc_info.para_shape(para_shape_id);
            overlay_para_shape(&mut eff_ps, &direct_ps, &ps_base_default);
        }

        // 5. Overlay explicit run CharShape (when non-zero)
        if char_shape_id != 0 {
            let direct_cs = self.doc_info.char_shape(char_shape_id);
            overlay_char_shape(&mut eff_cs, &direct_cs, &cs_base_default);
        }

        // 6. Project onto active 7-script ScriptGroup slot and pack into u64 bitfield
        let mut resolved_char = ResolvedCharStyle::from_char_shape(&eff_cs, script);
        for ov in style_ov_chain {
            resolved_char = resolved_char.apply_override(ov);
        }

        ResolvedStylePair {
            para: ResolvedParaStyle::from_para_shape(&eff_ps),
            char_style: resolved_char,
        }
    }
}

/// Overlay every field of `layer` that differs from `base_default` onto `target`.
fn overlay_para_shape(target: &mut ParaShape, layer: &ParaShape, base: &ParaShape) {
    if layer.alignment != base.alignment {
        target.alignment = layer.alignment;
    }
    if layer.margin_left != base.margin_left {
        target.margin_left = layer.margin_left;
    }
    if layer.margin_right != base.margin_right {
        target.margin_right = layer.margin_right;
    }
    if layer.indent != base.indent {
        target.indent = layer.indent;
    }
    if layer.space_before != base.space_before {
        target.space_before = layer.space_before;
    }
    if layer.space_after != base.space_after {
        target.space_after = layer.space_after;
    }
    if layer.line_spacing_kind != base.line_spacing_kind {
        target.line_spacing_kind = layer.line_spacing_kind;
    }
    if layer.line_spacing_value != base.line_spacing_value {
        target.line_spacing_value = layer.line_spacing_value;
    }
    if layer.tab_def_id != base.tab_def_id {
        target.tab_def_id = layer.tab_def_id;
    }
    if layer.border_fill_id != base.border_fill_id {
        target.border_fill_id = layer.border_fill_id;
    }
    if layer.heading_kind != base.heading_kind {
        target.heading_kind = layer.heading_kind;
    }
    if layer.heading_id != base.heading_id {
        target.heading_id = layer.heading_id;
    }
    if layer.heading_level != base.heading_level {
        target.heading_level = layer.heading_level;
    }
    if layer.keep_with_next != base.keep_with_next {
        target.keep_with_next = layer.keep_with_next;
    }
    if layer.keep_lines_together != base.keep_lines_together {
        target.keep_lines_together = layer.keep_lines_together;
    }
    if layer.page_break_before != base.page_break_before {
        target.page_break_before = layer.page_break_before;
    }
    if layer.break_latin_word != base.break_latin_word {
        target.break_latin_word = layer.break_latin_word;
    }
    if layer.break_non_latin_word != base.break_non_latin_word {
        target.break_non_latin_word = layer.break_non_latin_word;
    }
    if layer.widow_orphan != base.widow_orphan {
        target.widow_orphan = layer.widow_orphan;
    }
    if layer.auto_space_ea_en != base.auto_space_ea_en {
        target.auto_space_ea_en = layer.auto_space_ea_en;
    }
    if layer.auto_space_ea_num != base.auto_space_ea_num {
        target.auto_space_ea_num = layer.auto_space_ea_num;
    }
    if layer.condense != base.condense {
        target.condense = layer.condense;
    }
    if layer.snap_to_grid != base.snap_to_grid {
        target.snap_to_grid = layer.snap_to_grid;
    }
    if layer.font_line_height != base.font_line_height {
        target.font_line_height = layer.font_line_height;
    }
    if layer.single_line != base.single_line {
        target.single_line = layer.single_line;
    }
    if layer.suppress_line_numbers != base.suppress_line_numbers {
        target.suppress_line_numbers = layer.suppress_line_numbers;
    }
    if layer.vertical_align != base.vertical_align {
        target.vertical_align = layer.vertical_align;
    }
    if layer.border_spacing != base.border_spacing {
        target.border_spacing = layer.border_spacing;
    }
    if layer.border_connect != base.border_connect {
        target.border_connect = layer.border_connect;
    }
    if layer.border_ignore_margin != base.border_ignore_margin {
        target.border_ignore_margin = layer.border_ignore_margin;
    }
}

/// Overlay every field of `layer` that differs from `base_default` onto `target`.
fn overlay_char_shape(target: &mut CharShape, layer: &CharShape, base: &CharShape) {
    for i in 0..ScriptGroup::COUNT {
        if layer.font_ids[i] != base.font_ids[i] {
            target.font_ids[i] = layer.font_ids[i];
        }
        if layer.ratios[i] != base.ratios[i] {
            target.ratios[i] = layer.ratios[i];
        }
        if layer.spacings[i] != base.spacings[i] {
            target.spacings[i] = layer.spacings[i];
        }
        if layer.rel_sizes[i] != base.rel_sizes[i] {
            target.rel_sizes[i] = layer.rel_sizes[i];
        }
        if layer.char_offsets[i] != base.char_offsets[i] {
            target.char_offsets[i] = layer.char_offsets[i];
        }
    }
    if layer.base_size != base.base_size {
        target.base_size = layer.base_size;
    }
    if layer.bold != base.bold {
        target.bold = layer.bold;
    }
    if layer.italic != base.italic {
        target.italic = layer.italic;
    }
    if layer.underline != base.underline {
        target.underline = layer.underline;
    }
    if layer.strikeout != base.strikeout {
        target.strikeout = layer.strikeout;
    }
    if layer.outline != base.outline {
        target.outline = layer.outline;
    }
    if layer.shadow != base.shadow {
        target.shadow = layer.shadow;
    }
    if layer.emboss != base.emboss {
        target.emboss = layer.emboss;
    }
    if layer.engrave != base.engrave {
        target.engrave = layer.engrave;
    }
    if layer.superscript != base.superscript {
        target.superscript = layer.superscript;
    }
    if layer.subscript != base.subscript {
        target.subscript = layer.subscript;
    }
    if layer.text_color != base.text_color {
        target.text_color = layer.text_color;
    }
    if layer.shade_color != base.shade_color {
        target.shade_color = layer.shade_color;
    }
    if layer.ratio_percent != base.ratio_percent {
        target.ratio_percent = layer.ratio_percent;
    }
    if layer.spacing_percent != base.spacing_percent {
        target.spacing_percent = layer.spacing_percent;
    }
    if layer.underline_shape != base.underline_shape {
        target.underline_shape = layer.underline_shape;
    }
    if layer.underline_color != base.underline_color {
        target.underline_color = layer.underline_color;
    }
    if layer.outline_type != base.outline_type {
        target.outline_type = layer.outline_type;
    }
    if layer.shadow_type != base.shadow_type {
        target.shadow_type = layer.shadow_type;
    }
    if layer.shadow_offset_x != base.shadow_offset_x {
        target.shadow_offset_x = layer.shadow_offset_x;
    }
    if layer.shadow_offset_y != base.shadow_offset_y {
        target.shadow_offset_y = layer.shadow_offset_y;
    }
    if layer.shadow_color != base.shadow_color {
        target.shadow_color = layer.shadow_color;
    }
    if layer.strikeout_shape != base.strikeout_shape {
        target.strikeout_shape = layer.strikeout_shape;
    }
    if layer.strikeout_color != base.strikeout_color {
        target.strikeout_color = layer.strikeout_color;
    }
    if layer.overline_shape != base.overline_shape {
        target.overline_shape = layer.overline_shape;
    }
    if layer.overline_color != base.overline_color {
        target.overline_color = layer.overline_color;
    }
    if layer.sym_mark != base.sym_mark {
        target.sym_mark = layer.sym_mark;
    }
    if layer.use_font_space != base.use_font_space {
        target.use_font_space = layer.use_font_space;
    }
    if layer.use_kerning != base.use_kerning {
        target.use_kerning = layer.use_kerning;
    }
    if layer.border_fill_id != base.border_fill_id {
        target.border_fill_id = layer.border_fill_id;
    }
}

// ── Style Deduplicator & Garbage Collector (`compact_doc_info`) ─────────────

/// Summary of entries removed/merged and ID remap tables produced by [`compact_doc_info`].
#[derive(Debug, Clone, Default)]
pub struct CompactionReport {
    pub char_shapes_before: usize,
    pub char_shapes_after: usize,
    pub para_shapes_before: usize,
    pub para_shapes_after: usize,
    pub border_fills_before: usize,
    pub border_fills_after: usize,
    pub char_shape_remap: HashMap<u16, u16>,
    pub para_shape_remap: HashMap<u16, u16>,
    pub border_fill_remap: HashMap<u16, u16>,
    pub rewritten_references: usize,
}

impl CompactionReport {
    pub fn total_removed(&self) -> usize {
        self.char_shapes_before
            .saturating_sub(self.char_shapes_after)
            + self
                .para_shapes_before
                .saturating_sub(self.para_shapes_after)
            + self
                .border_fills_before
                .saturating_sub(self.border_fills_after)
    }
}

#[derive(Default)]
struct LiveStyleIdCollector {
    para_shapes: HashSet<u16>,
    char_shapes: HashSet<u16>,
    border_fills: HashSet<u16>,
}

impl DocumentVisitor for LiveStyleIdCollector {
    fn visit_paragraph(&mut self, para: &Paragraph) -> VisitControl {
        self.para_shapes.insert(para.para_shape_id);
        VisitControl::Continue
    }

    fn visit_run(&mut self, run: &Run) -> VisitControl {
        self.char_shapes.insert(run.char_shape_id);
        VisitControl::Continue
    }

    fn visit_table(&mut self, table: &Table) -> VisitControl {
        self.border_fills.insert(table.border_fill_id);
        VisitControl::Continue
    }

    fn visit_table_cell(&mut self, cell: &TableCell) -> VisitControl {
        self.border_fills.insert(cell.border_fill_id);
        VisitControl::Continue
    }

    fn visit_text_box(&mut self, tb: &TextBoxObject) -> VisitControl {
        self.border_fills.insert(tb.border_fill_id);
        VisitControl::Continue
    }
}

/// Remove unreferenced and duplicate `BorderFill`, `ParaShape`, and `CharShape` entries
/// from `doc.doc_info` and remap every reference cleanly across the entire [`Document`].
///
/// Guarantees:
/// - Default slot `0` is always retained at ID `0` for all three tables (when non-empty).
/// - Compacts `BorderFill` first, remaps `ParaShape`/`CharShape` border references, and then
///   deduplicates `ParaShape` and `CharShape` so entries that only differed by duplicate
///   `BorderFill` IDs also coalesce.
/// - Preserves semantic document identity (`DocumentFingerprint::compute` is invariant).
pub fn compact_doc_info(doc: &mut Document) -> CompactionReport {
    let mut report = CompactionReport {
        char_shapes_before: doc.doc_info.char_shapes.len(),
        para_shapes_before: doc.doc_info.para_shapes.len(),
        border_fills_before: doc.doc_info.border_fills.len(),
        ..CompactionReport::default()
    };

    // Step 1: Discover all live IDs referenced anywhere in the document tree + styles.
    let mut live = LiveStyleIdCollector::default();
    live.para_shapes.insert(0);
    live.char_shapes.insert(0);
    live.border_fills.insert(0);
    for st in &doc.doc_info.styles {
        live.para_shapes.insert(st.para_shape_id);
        live.char_shapes.insert(st.char_shape_id);
    }
    walk_document(doc, &mut live);

    // Transitively mark border_fills referenced by live ParaShapes and live CharShapes.
    for ps in &doc.doc_info.para_shapes {
        if live.para_shapes.contains(&ps.id) {
            live.border_fills.insert(ps.border_fill_id);
        }
    }
    for cs in &doc.doc_info.char_shapes {
        if live.char_shapes.contains(&cs.id)
            && let Some(bf_id) = cs.border_fill_id
        {
            live.border_fills.insert(bf_id);
        }
    }

    // Step 2: Deduplicate & compact BorderFills.
    let (new_bfs, bf_remap) = compact_border_fills(&doc.doc_info.border_fills, &live.border_fills);
    doc.doc_info.border_fills = new_bfs;

    // Step 3: Remap border_fill_id on live ParaShapes & CharShapes BEFORE deduplicating them.
    for ps in &mut doc.doc_info.para_shapes {
        if let Some(&new_bf) = bf_remap.get(&ps.border_fill_id) {
            ps.border_fill_id = new_bf;
        }
    }
    for cs in &mut doc.doc_info.char_shapes {
        if let Some(bf_id) = &mut cs.border_fill_id
            && let Some(&new_bf) = bf_remap.get(bf_id)
        {
            *bf_id = new_bf;
        }
    }

    // Step 4: Deduplicate & compact ParaShapes and CharShapes.
    let (new_ps, ps_remap) = compact_para_shapes(&doc.doc_info.para_shapes, &live.para_shapes);
    doc.doc_info.para_shapes = new_ps;

    let (new_cs, cs_remap) = compact_char_shapes(&doc.doc_info.char_shapes, &live.char_shapes);
    doc.doc_info.char_shapes = new_cs;

    // Step 5: Rewrite all references in StyleDefs and throughout the document AST.
    // Note: We intentionally do NOT call `remapper.apply(doc)` because `para_shapes` and
    // `char_shapes` already had their `border_fill_id` remapped in Step 3 (avoiding double remap).
    let mut rewritten = 0usize;
    for st in &mut doc.doc_info.styles {
        if let Some(&new_ps_id) = ps_remap.get(&st.para_shape_id)
            && st.para_shape_id != new_ps_id
        {
            st.para_shape_id = new_ps_id;
            rewritten += 1;
        }
        if let Some(&new_cs_id) = cs_remap.get(&st.char_shape_id)
            && st.char_shape_id != new_cs_id
        {
            st.char_shape_id = new_cs_id;
            rewritten += 1;
        }
    }

    let mut remapper = StyleRemapper {
        char_shape_map: cs_remap.clone(),
        para_shape_map: ps_remap.clone(),
        border_fill_map: bf_remap.clone(),
        ..StyleRemapper::default()
    };
    walk_document_mut(doc, &mut remapper);
    rewritten += remapper.remapped_count;

    report.char_shapes_after = doc.doc_info.char_shapes.len();
    report.para_shapes_after = doc.doc_info.para_shapes.len();
    report.border_fills_after = doc.doc_info.border_fills.len();
    report.char_shape_remap = cs_remap;
    report.para_shape_remap = ps_remap;
    report.border_fill_remap = bf_remap;
    report.rewritten_references = rewritten;
    report
}

fn canonical_border_fill(bf: &BorderFill) -> BorderFill {
    let mut c = bf.clone();
    c.id = 0;
    c
}

fn compact_border_fills(
    entries: &[BorderFill],
    live_ids: &HashSet<u16>,
) -> (Vec<BorderFill>, HashMap<u16, u16>) {
    let mut out: Vec<BorderFill> = Vec::with_capacity(entries.len());
    let mut canon: Vec<BorderFill> = Vec::with_capacity(entries.len());
    let mut remap: HashMap<u16, u16> = HashMap::new();

    for entry in entries {
        if !live_ids.contains(&entry.id) {
            continue;
        }
        let key = canonical_border_fill(entry);
        // Pin ID 0 at slot 0; allow other live entries to deduplicate against any existing entry.
        if entry.id != 0
            && let Some(existing_idx) = canon.iter().position(|c| *c == key)
        {
            remap.insert(entry.id, existing_idx as u16);
            continue;
        }
        let new_id = out.len() as u16;
        let mut stored = entry.clone();
        stored.id = new_id;
        out.push(stored);
        canon.push(key);
        remap.insert(entry.id, new_id);
    }

    (out, remap)
}

fn canonical_para_shape(ps: &ParaShape) -> ParaShape {
    let mut c = ps.clone();
    c.id = 0;
    c.raw_attrs = c.encode_hwp5_attrs();
    c.raw_data = None;
    c
}

fn compact_para_shapes(
    entries: &[ParaShape],
    live_ids: &HashSet<u16>,
) -> (Vec<ParaShape>, HashMap<u16, u16>) {
    let mut out: Vec<ParaShape> = Vec::with_capacity(entries.len());
    let mut canon: Vec<ParaShape> = Vec::with_capacity(entries.len());
    let mut remap: HashMap<u16, u16> = HashMap::new();

    for entry in entries {
        if !live_ids.contains(&entry.id) {
            continue;
        }
        let key = canonical_para_shape(entry);
        if entry.id != 0
            && let Some(existing_idx) = canon.iter().position(|c| *c == key)
        {
            remap.insert(entry.id, existing_idx as u16);
            continue;
        }
        let new_id = out.len() as u16;
        let mut stored = entry.clone();
        stored.id = new_id;
        out.push(stored);
        canon.push(key);
        remap.insert(entry.id, new_id);
    }

    (out, remap)
}

fn canonical_char_shape(cs: &CharShape) -> CharShape {
    let mut c = cs.clone();
    c.id = 0;
    c.raw_attr = c.encode_hwp5_attr();
    c.raw_data = None;
    c
}

fn compact_char_shapes(
    entries: &[CharShape],
    live_ids: &HashSet<u16>,
) -> (Vec<CharShape>, HashMap<u16, u16>) {
    let mut out: Vec<CharShape> = Vec::with_capacity(entries.len());
    let mut canon: Vec<CharShape> = Vec::with_capacity(entries.len());
    let mut remap: HashMap<u16, u16> = HashMap::new();

    for entry in entries {
        if !live_ids.contains(&entry.id) {
            continue;
        }
        let key = canonical_char_shape(entry);
        if entry.id != 0
            && let Some(existing_idx) = canon.iter().position(|c| *c == key)
        {
            remap.insert(entry.id, existing_idx as u16);
            continue;
        }
        let new_id = out.len() as u16;
        let mut stored = entry.clone();
        stored.id = new_id;
        out.push(stored);
        canon.push(key);
        remap.insert(entry.id, new_id);
    }

    (out, remap)
}

/// Convenience helper converting [`ColorRef`] to [`Color32`] inside cascade callers.
#[inline]
pub const fn color_ref_to_32(c: ColorRef) -> Color32 {
    Color32::from_color_ref(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::docinfo::FontFace;
    use crate::model::paragraph::{InlineControl, TextBoxObject};
    use crate::model::table::TextWrapMode;
    use crate::model::visitor::DocumentFingerprint;

    #[test]
    fn full_hierarchy_inheritance_seven_scripts_and_direct_override() {
        let mut doc = Document::new_blank();
        doc.doc_info.fonts.push(FontFace::new(2, "Malgun Gothic"));
        doc.doc_info.fonts.push(FontFace::new(3, "Times New Roman"));

        // Base style 0 (Normal): 11pt, Left aligned
        doc.doc_info.char_shapes[0].base_size = HwpUnit::from_pt(11.0);
        doc.doc_info.para_shapes[0].space_after = HwpUnit::from_pt(4.0);

        // Parent style 1 (Heading Base): Bold, navy text, keep_with_next, Latin font = 3
        let mut parent_cs = CharShape {
            bold: true,
            text_color: ColorRef::rgb(20, 40, 80),
            ..CharShape::default()
        };
        parent_cs.font_ids[ScriptGroup::Hangul.index()] = 2;
        parent_cs.font_ids[ScriptGroup::Latin.index()] = 3;
        parent_cs.rel_sizes[ScriptGroup::Latin.index()] = 90;
        let parent_cs_id = doc.doc_info.push_char_shape(parent_cs);
        let parent_ps_id = doc.doc_info.push_para_shape(ParaShape {
            keep_with_next: true,
            alignment: Alignment::Center,
            ..ParaShape::default()
        });
        doc.doc_info.styles.push(StyleDef {
            id: 1,
            name: "제목 기본".to_string(),
            english_name: "Heading Base".to_string(),
            para_shape_id: parent_ps_id,
            char_shape_id: parent_cs_id,
        });

        // Child style 2 (Heading Sub): overrides size to 16pt & space_before to 12pt
        let child_cs_id = doc.doc_info.push_char_shape(CharShape {
            base_size: HwpUnit::from_pt(16.0),
            ..CharShape::default()
        });
        let child_ps_id = doc.doc_info.push_para_shape(ParaShape {
            space_before: HwpUnit::from_pt(12.0),
            ..ParaShape::default()
        });
        doc.doc_info.styles.push(StyleDef {
            id: 2,
            name: "제목 2".to_string(),
            english_name: "Heading 2".to_string(),
            para_shape_id: child_ps_id,
            char_shape_id: child_cs_id,
        });

        // Direct run CharShape: adds italic + underline
        let run_cs_id = doc.doc_info.push_char_shape(CharShape {
            italic: true,
            underline: UnderlineKind::Bottom,
            ..CharShape::default()
        });

        let mut cascade = StyleCascade::new(&doc.doc_info);
        cascade.set_parent(2, 1);

        // Verify chain order: 0 -> 1 -> 2, no cycle
        let chain = cascade.resolve_style_chain(2);
        assert_eq!(chain.chain, vec![0, 1, 2]);
        assert!(!chain.cycle_detected);

        // Resolve for Hangul
        let pair_ko = cascade.resolve(2, 0, run_cs_id, ScriptGroup::Hangul);
        assert!(pair_ko.char_style.is_bold()); // from style 1
        assert!(pair_ko.char_style.is_italic()); // from run CharShape
        assert_eq!(pair_ko.char_style.underline(), UnderlineKind::Bottom);
        assert_eq!(pair_ko.char_style.base_size, HwpUnit::from_pt(16.0)); // from style 2
        assert_eq!(pair_ko.char_style.effective_size, HwpUnit::from_pt(16.0));
        assert_eq!(pair_ko.char_style.text_color, Color32::from_rgb(20, 40, 80)); // from style 1
        assert_eq!(
            cascade.resolve_font_name(pair_ko.char_style),
            "Malgun Gothic"
        );
        assert!(
            pair_ko
                .para
                .has_flag(ResolvedParaStyle::FLAG_KEEP_WITH_NEXT)
        ); // from style 1
        assert_eq!(pair_ko.para.alignment(), Alignment::Center); // from style 1
        assert_eq!(pair_ko.para.space_before, HwpUnit::from_pt(12.0)); // from style 2
        assert_eq!(pair_ko.para.space_after, HwpUnit::from_pt(4.0)); // from style 0

        // Resolve for Latin (7-script slot switches font & 90% rel_size!)
        let latin = cascade.resolve_for_char(2, 0, run_cs_id, 'A');
        assert_eq!(latin.script(), ScriptGroup::Latin);
        assert_eq!(cascade.resolve_font_name(latin), "Times New Roman");
        assert_eq!(latin.rel_size, 90);
        assert_eq!(latin.effective_size, HwpUnit::from_pt(14.4)); // 16pt * 0.9

        // Cache hit verification
        let hits_before = cascade.cache_hits();
        let cached = cascade.resolve_char(2, 0, run_cs_id, ScriptGroup::Latin);
        assert_eq!(cached, latin);
        assert_eq!(cascade.cache_hits(), hits_before + 1);

        // Direct run override (superscript scales effective size by 0.58 and overrides color)
        let overridden = cascade.resolve_char_with_override(
            2,
            0,
            run_cs_id,
            ScriptGroup::Hangul,
            &DirectRunOverride {
                superscript: Some(true),
                text_color: Some(Color32::RED),
                bold: Some(false),
                ..DirectRunOverride::default()
            },
        );
        assert!(!overridden.is_bold());
        assert!(overridden.is_superscript());
        assert_eq!(overridden.text_color, Color32::RED);
        assert_eq!(
            overridden.effective_size,
            HwpUnit::new((1600.0 * 0.58_f64).round() as i32)
        );
    }

    #[test]
    fn style_parent_cycle_guard_handles_self_and_mutual_cycles() {
        let mut doc = Document::new_blank();
        for id in 1..=3u16 {
            doc.doc_info.styles.push(StyleDef {
                id,
                name: format!("Style {id}"),
                english_name: format!("Style {id}"),
                para_shape_id: 0,
                char_shape_id: 0,
            });
        }

        let mut cascade = StyleCascade::new(&doc.doc_info);
        // Self-cycle: 1 -> 1
        cascade.set_parent(1, 1);
        let self_chain = cascade.resolve_style_chain(1);
        assert!(self_chain.cycle_detected);
        assert_eq!(self_chain.chain, vec![1]);

        // Mutual cycle: 2 -> 3 -> 2
        cascade.set_parent(2, 3);
        cascade.set_parent(3, 2);
        let mutual = cascade.resolve_style_chain(2);
        assert!(mutual.cycle_detected);
        assert_eq!(mutual.chain, vec![3, 2]);

        // Resolving across a cyclic style terminates cleanly and caches normally
        let resolved = cascade.resolve(2, 0, 0, ScriptGroup::Hangul);
        assert_eq!(resolved.char_style.base_size, HwpUnit::from_pt(10.0));
    }

    #[test]
    fn compact_doc_info_removes_unused_merges_duplicates_and_preserves_fingerprint() {
        let mut doc = Document::sample_demo();

        // Add unused BorderFills, duplicate BorderFills (chained IDs), unused & duplicate CharShapes/ParaShapes
        let unused_bf = BorderFill::solid_box(3, Some(ColorRef::rgb(10, 20, 30)));
        let dup_bf_of_1 = BorderFill::solid_box(4, None); // identical to id=1
        let kept_bf = BorderFill::solid_box(5, Some(ColorRef::rgb(255, 250, 200)));
        let dup_kept_bf = BorderFill::solid_box(6, Some(ColorRef::rgb(255, 250, 200)));
        doc.doc_info.border_fills.push(unused_bf);
        doc.doc_info.border_fills.push(dup_bf_of_1);
        doc.doc_info.border_fills.push(kept_bf);
        doc.doc_info.border_fills.push(dup_kept_bf);

        // Two ParaShapes differing ONLY by pointing to duplicate BorderFills 5 vs 6
        let ps_a = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Right,
            border_fill_id: 5,
            ..ParaShape::default()
        });
        let ps_b = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Right,
            border_fill_id: 6,
            ..ParaShape::default()
        });
        let _unused_ps = doc.doc_info.push_para_shape(ParaShape {
            alignment: Alignment::Distribute,
            ..ParaShape::default()
        });

        // Two identical CharShapes + one unused
        let cs_a = doc.doc_info.push_char_shape(CharShape {
            bold: true,
            italic: true,
            border_fill_id: Some(4), // duplicate of bf 1
            ..CharShape::default()
        });
        let cs_b = doc.doc_info.push_char_shape(CharShape {
            bold: true,
            italic: true,
            border_fill_id: Some(1),
            ..CharShape::default()
        });
        let _unused_cs = doc.doc_info.push_char_shape(CharShape {
            strikeout: true,
            ..CharShape::default()
        });

        // Reference ps_a/cs_a and ps_b/cs_b inside body & a nested TextBox
        doc.sections[0]
            .paragraphs
            .push(Paragraph::styled_text(ps_a, cs_a, "Paragraph A"));
        doc.sections[0].paragraphs.push(Paragraph {
            para_shape_id: ps_b,
            runs: vec![
                Run::text(cs_b, "Paragraph B"),
                Run::control(
                    cs_b,
                    InlineControl::TextBox(Box::new(TextBoxObject {
                        width: HwpUnit::from_mm(50.0),
                        height: HwpUnit::from_mm(20.0),
                        border_fill_id: 6,
                        treat_as_char: true,
                        wrap_mode: TextWrapMode::TopAndBottom,
                        paragraphs: vec![Paragraph::styled_text(ps_b, cs_b, "Inside TextBox")],
                    })),
                ),
            ],
            ..Paragraph::default()
        });

        let fp_before = DocumentFingerprint::compute(&doc);
        let report = compact_doc_info(&mut doc);
        let fp_after = DocumentFingerprint::compute(&doc);

        // Compaction MUST preserve canonical document fingerprint identically!
        assert_eq!(fp_before.sha256, fp_after.sha256);
        assert_eq!(fp_before.fnv1a_64, fp_after.fnv1a_64);

        // Verify unused & duplicates were eliminated
        assert!(report.total_removed() >= 5);
        assert!(report.border_fills_after < report.border_fills_before);
        assert!(report.para_shapes_after < report.para_shapes_before);
        assert!(report.char_shapes_after < report.char_shapes_before);

        // ps_a & ps_b coalesced to the exact same compacted ParaShape ID!
        assert_eq!(
            report.para_shape_remap.get(&ps_a),
            report.para_shape_remap.get(&ps_b)
        );
        // cs_a & cs_b coalesced to the exact same compacted CharShape ID!
        assert_eq!(
            report.char_shape_remap.get(&cs_a),
            report.char_shape_remap.get(&cs_b)
        );
        // Dense sequential IDs 0..len
        for (i, cs) in doc.doc_info.char_shapes.iter().enumerate() {
            assert_eq!(cs.id as usize, i);
        }
        for (i, ps) in doc.doc_info.para_shapes.iter().enumerate() {
            assert_eq!(ps.id as usize, i);
        }
        for (i, bf) in doc.doc_info.border_fills.iter().enumerate() {
            assert_eq!(bf.id as usize, i);
        }
    }
}
