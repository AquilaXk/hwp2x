//! Ruby / Dutmal (`덧말`) Layout Solver (Spec §1.8).
//!
//! Solves `Top` / `Bottom` / `Center` placement and `Left` / `Center` / `Right` / `Justify` /
//! `Distribute` / `Divide` alignment over base text, automatically expanding the inline box
//! width to `max(W_main, W_ruby)` when the ruby annotation is wider than the base text.

use crate::model::{RubyAlign as ModelRubyAlign, RubyPosition as ModelRubyPosition, RubyText};
use crate::paint::{
    PaintColor, PaintCommand, RubyAlign as PaintRubyAlign, RubyPosition as PaintRubyPosition,
    RubyRun, TextDecorations,
};
use crate::renderer::font_env::FontCategory;
use crate::renderer::font_metrics::measure_glyph_advance_for_category_px;

/// Positioned glyph or word segment inside a ruby or main text line (used for Distribute/Divide).
#[derive(Debug, Clone, PartialEq)]
pub struct RubyPositionedFragment {
    pub text: String,
    /// Relative X offset from the ruby inline box's left edge (px).
    pub rel_x: f64,
    pub width_px: f64,
}

/// Complete solved geometry for a Ruby / Dutmal (`덧말`) inline box.
#[derive(Debug, Clone, PartialEq)]
pub struct RubyLayout {
    pub main_text: String,
    pub ruby_text: String,
    pub position: ModelRubyPosition,
    pub align: ModelRubyAlign,
    pub main_font_size_px: f64,
    pub ruby_font_size_px: f64,
    /// Natural width of `main_text` (px).
    pub main_natural_width_px: f64,
    /// Natural width of `ruby_text` (px).
    pub ruby_natural_width_px: f64,
    /// Total inline box width = `max(main_natural_width_px, ruby_natural_width_px)` (px).
    pub box_width_px: f64,
    /// Relative X start of `main_text` inside the box.
    pub main_offset_x: f64,
    /// Relative X start of `ruby_text` inside the box.
    pub ruby_offset_x: f64,
    /// Relative baseline Y offset of `ruby_text` relative to the main text's baseline
    /// (negative = above baseline for `Top`, positive = below baseline for `Bottom`).
    pub ruby_baseline_offset_y: f64,
    /// Visual ascent expansion above baseline (px) including ruby when `position == Top`.
    pub visual_ascent_px: f64,
    /// Visual descent expansion below baseline (px) including ruby when `position == Bottom`.
    pub visual_descent_px: f64,
    /// Per-fragment positioned layout for `main_text` (expanded when `ruby > main` with Distribute/Divide).
    pub main_fragments: Vec<RubyPositionedFragment>,
    /// Per-fragment positioned layout for `ruby_text` (expanded when `main > ruby` with Distribute/Divide).
    pub ruby_fragments: Vec<RubyPositionedFragment>,
}

/// Convert `model::RubyPosition` to `paint::RubyPosition`.
pub const fn to_paint_ruby_position(pos: ModelRubyPosition) -> PaintRubyPosition {
    match pos {
        ModelRubyPosition::Top => PaintRubyPosition::Top,
        ModelRubyPosition::Bottom => PaintRubyPosition::Bottom,
        ModelRubyPosition::Center => PaintRubyPosition::Center,
    }
}

/// Convert `model::RubyAlign` to `paint::RubyAlign`.
pub const fn to_paint_ruby_align(align: ModelRubyAlign) -> PaintRubyAlign {
    match align {
        ModelRubyAlign::Left => PaintRubyAlign::Left,
        ModelRubyAlign::Right => PaintRubyAlign::Right,
        ModelRubyAlign::Center => PaintRubyAlign::Center,
        ModelRubyAlign::Justify | ModelRubyAlign::Distribute => PaintRubyAlign::Distribute,
        ModelRubyAlign::Divide => PaintRubyAlign::Divide,
    }
}

/// Measure a string at `font_size_px` under `category`, returning `(total_width, per_char_widths)`.
fn measure_chars(
    text: &str,
    category: FontCategory,
    font_size_px: f64,
    bold: bool,
) -> (f64, Vec<(char, f64)>) {
    let mut total = 0.0;
    let mut items = Vec::new();
    for ch in text.chars() {
        let adv = measure_glyph_advance_for_category_px(ch, category, font_size_px, bold);
        total += adv;
        items.push((ch, adv));
    }
    (total, items)
}

/// Lay out `chars` inside `box_width` according to `align`, returning `(start_x, fragments)`.
fn align_ruby_string(
    text: &str,
    char_widths: &[(char, f64)],
    natural_width: f64,
    box_width: f64,
    align: ModelRubyAlign,
) -> (f64, Vec<RubyPositionedFragment>) {
    let slack = (box_width - natural_width).max(0.0);
    if char_widths.is_empty() {
        return (0.0, Vec::new());
    }

    if slack <= 1e-6 {
        return (
            0.0,
            vec![RubyPositionedFragment {
                text: text.to_string(),
                rel_x: 0.0,
                width_px: natural_width,
            }],
        );
    }

    match align {
        ModelRubyAlign::Left => (
            0.0,
            vec![RubyPositionedFragment {
                text: text.to_string(),
                rel_x: 0.0,
                width_px: natural_width,
            }],
        ),
        ModelRubyAlign::Right => (
            slack,
            vec![RubyPositionedFragment {
                text: text.to_string(),
                rel_x: slack,
                width_px: natural_width,
            }],
        ),
        ModelRubyAlign::Center => {
            let offset = slack * 0.5;
            (
                offset,
                vec![RubyPositionedFragment {
                    text: text.to_string(),
                    rel_x: offset,
                    width_px: natural_width,
                }],
            )
        }
        ModelRubyAlign::Distribute | ModelRubyAlign::Justify => {
            let n = char_widths.len();
            if n == 1 {
                let offset = slack * 0.5;
                return (
                    offset,
                    vec![RubyPositionedFragment {
                        text: text.to_string(),
                        rel_x: offset,
                        width_px: natural_width,
                    }],
                );
            }
            // Equal gaps between all `n` characters (`n - 1` gaps), spanning `[0, box_width]`.
            let gap = slack / (n - 1) as f64;
            let mut cursor = 0.0;
            let mut frags = Vec::with_capacity(n);
            for (idx, &(ch, w)) in char_widths.iter().enumerate() {
                frags.push(RubyPositionedFragment {
                    text: ch.to_string(),
                    rel_x: cursor,
                    width_px: w,
                });
                cursor += w;
                if idx + 1 < n {
                    cursor += gap;
                }
            }
            (0.0, frags)
        }
        ModelRubyAlign::Divide => {
            // Half-gap on outer margins, full gap between inner characters (`1-2-1` Japanese/Korean ruby rhythm),
            // or word-level distribution when spaces exist.
            let space_count = char_widths.iter().filter(|(c, _)| *c == ' ').count();
            if space_count > 0 {
                let extra_per_space = slack / space_count as f64;
                let mut cursor = 0.0;
                let mut frags = Vec::new();
                let mut buf = String::new();
                let mut seg_start = 0.0;
                let mut seg_w = 0.0;
                for &(ch, w) in char_widths {
                    if ch == ' ' {
                        if !buf.is_empty() {
                            frags.push(RubyPositionedFragment {
                                text: std::mem::take(&mut buf),
                                rel_x: seg_start,
                                width_px: seg_w,
                            });
                            seg_w = 0.0;
                        }
                        cursor += w + extra_per_space;
                        seg_start = cursor;
                    } else {
                        if buf.is_empty() {
                            seg_start = cursor;
                        }
                        buf.push(ch);
                        seg_w += w;
                        cursor += w;
                    }
                }
                if !buf.is_empty() {
                    frags.push(RubyPositionedFragment {
                        text: buf,
                        rel_x: seg_start,
                        width_px: seg_w,
                    });
                }
                let first_x = frags.first().map_or(0.0, |f| f.rel_x);
                (first_x, frags)
            } else {
                // `1 : 2 : 1` ruby division across `n` chars: outer margin = slack / (2 * n), inner gap = slack / n
                let n = char_widths.len();
                let inner_gap = slack / n as f64;
                let margin = inner_gap * 0.5;
                let mut cursor = margin;
                let mut frags = Vec::with_capacity(n);
                for (idx, &(ch, w)) in char_widths.iter().enumerate() {
                    frags.push(RubyPositionedFragment {
                        text: ch.to_string(),
                        rel_x: cursor,
                        width_px: w,
                    });
                    cursor += w;
                    if idx + 1 < n {
                        cursor += inner_gap;
                    }
                }
                (margin, frags)
            }
        }
    }
}

/// Solve complete Ruby / Dutmal (`덧말`) layout for `ruby` at `main_font_size_px`.
pub fn solve_ruby_layout(
    ruby: &RubyText,
    main_font_size_px: f64,
    category: FontCategory,
    bold: bool,
) -> RubyLayout {
    let main_fs = main_font_size_px.max(1.0);
    let ratio = if ruby.sz_ratio == 0 {
        0.5
    } else {
        (f64::from(ruby.sz_ratio.clamp(10, 200))) / 100.0
    };
    let ruby_fs = (main_fs * ratio).max(1.0);

    let (main_w, main_chars) = measure_chars(&ruby.main_text, category, main_fs, bold);
    let (ruby_w, ruby_chars) = measure_chars(&ruby.ruby_text, category, ruby_fs, false);
    let box_width_px = main_w.max(ruby_w);

    let (main_offset_x, main_fragments) = align_ruby_string(
        &ruby.main_text,
        &main_chars,
        main_w,
        box_width_px,
        ruby.align,
    );
    let (ruby_offset_x, ruby_fragments) = align_ruby_string(
        &ruby.ruby_text,
        &ruby_chars,
        ruby_w,
        box_width_px,
        ruby.align,
    );

    let main_ascent = main_fs * 0.88;
    let main_descent = main_fs * 0.16;
    let ruby_ascent = ruby_fs * 0.88;
    let ruby_descent = ruby_fs * 0.16;
    let gap = (main_fs * 0.08).max(0.8);

    let (ruby_baseline_offset_y, visual_ascent_px, visual_descent_px) = match ruby.pos_type {
        ModelRubyPosition::Top => {
            // Place ruby directly above main ascent
            let ruby_bl = -(main_ascent + gap + ruby_descent);
            (
                ruby_bl,
                main_ascent + gap + ruby_descent + ruby_ascent,
                main_descent,
            )
        }
        ModelRubyPosition::Bottom => {
            // Place ruby directly below main descent
            let ruby_bl = main_descent + gap + ruby_ascent;
            (
                ruby_bl,
                main_ascent,
                main_descent + gap + ruby_ascent + ruby_descent,
            )
        }
        ModelRubyPosition::Center => {
            // Overlay centered vertically over main text
            let ruby_bl = -(main_ascent - ruby_ascent) * 0.5;
            (
                ruby_bl,
                main_ascent.max(ruby_ascent),
                main_descent.max(ruby_descent),
            )
        }
    };

    RubyLayout {
        main_text: ruby.main_text.clone(),
        ruby_text: ruby.ruby_text.clone(),
        position: ruby.pos_type,
        align: ruby.align,
        main_font_size_px: main_fs,
        ruby_font_size_px: ruby_fs,
        main_natural_width_px: main_w,
        ruby_natural_width_px: ruby_w,
        box_width_px,
        main_offset_x,
        ruby_offset_x,
        ruby_baseline_offset_y,
        visual_ascent_px,
        visual_descent_px,
        main_fragments,
        ruby_fragments,
    }
}

impl RubyLayout {
    /// Convert into Paint IR v2 [`RubyRun`] metadata anchored at `(box_x, main_baseline_y)`.
    pub fn to_paint_ruby_run(&self, box_x: f64, main_baseline_y: f64) -> RubyRun {
        RubyRun {
            main_text: self.main_text.clone(),
            sub_text: self.ruby_text.clone(),
            position: to_paint_ruby_position(self.position),
            align: to_paint_ruby_align(self.align),
            sub_font_size_px: self.ruby_font_size_px,
            sub_x: box_x + self.ruby_offset_x,
            sub_y: main_baseline_y + self.ruby_baseline_offset_y,
            sub_width_px: self.ruby_natural_width_px,
        }
    }

    /// Emit concrete `PaintCommand::DrawText` commands for both the base text and ruby annotation.
    pub fn emit_paint_commands(
        &self,
        box_x: f64,
        main_baseline_y: f64,
        font_family: &str,
        color: PaintColor,
        bold: bool,
        italic: bool,
    ) -> Vec<PaintCommand> {
        let mut cmds = Vec::with_capacity(self.main_fragments.len() + self.ruby_fragments.len());
        let paint_ruby = self.to_paint_ruby_run(box_x, main_baseline_y);

        for (idx, frag) in self.main_fragments.iter().enumerate() {
            let mut dec = TextDecorations::default();
            if idx == 0 {
                dec.ruby = Some(paint_ruby.clone());
            }
            cmds.push(PaintCommand::DrawText {
                x: box_x + frag.rel_x,
                y: main_baseline_y,
                text: frag.text.clone(),
                font_family: font_family.to_string(),
                font_resource_id: None,
                font_size_px: self.main_font_size_px,
                bold,
                italic,
                color,
                width_px: frag.width_px,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(dec),
                source_id: None,
                editor_only: false,
            });
        }

        let ruby_y = main_baseline_y + self.ruby_baseline_offset_y;
        for frag in &self.ruby_fragments {
            cmds.push(PaintCommand::DrawText {
                x: box_x + frag.rel_x,
                y: ruby_y,
                text: frag.text.clone(),
                font_family: font_family.to_string(),
                font_resource_id: None,
                font_size_px: self.ruby_font_size_px,
                bold: false,
                italic,
                color,
                width_px: frag.width_px,
                ratio_percent: 100,
                spacing_percent: 0,
                decorations: Box::new(TextDecorations::default()),
                source_id: None,
                editor_only: false,
            });
        }
        cmds
    }
}
