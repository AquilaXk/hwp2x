//! Multi-Script Baseline Alignment Engine & Baseline Grid Snapping.
//!
//! Models OpenType `BASE` table & CSS Inline Layout Level 3 multi-script baselines
//! (`Roman`, `Ideographic`, `Hanging`, `Central`, `Mathematical`, `Alphabetic`) to compute
//! exact Y-down vertical glyph shifts when mixing heterogeneous scripts and font sizes on
//! the same line — e.g. 12pt Hangul (`Ideographic`), 9pt Latin superscripts (`Roman` + super),
//! and 16pt Devanagari (`Hanging` shirorekha bar).
//!
//! Coordinate convention matches [`crate::renderer::typeset::script::ResolvedScriptStyle`]:
//! - `baseline_shift_px < 0.0` raises a glyph **upward** in Y-down screen coordinates.
//! - `baseline_shift_px > 0.0` lowers a glyph **downward** in Y-down screen coordinates.

use crate::renderer::font_env::{FontCategory, OpenTypeFontMetrics};

/// Six canonical typographic baseline kinds (OpenType `BASE` + CSS Inline Level 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BaselineKind {
    /// Western Roman baseline (`romn` — bottom of uppercase & x-height letters).
    #[default]
    Roman,
    /// Ideographic em-box bottom edge (`ideo` — Hangul, Hanja, Kanji, Kana).
    Ideographic,
    /// Hanging top-bar baseline (`hang` — Devanagari, Bengali, Gurmukhi, Tibetan shirorekha).
    Hanging,
    /// Geometric vertical center of the em-box (`cent` — vertical writing & centered symbols).
    Central,
    /// Mathematical operator axis (`math` — centers `+`, `-`, `=`, fraction bar).
    Mathematical,
    /// CSS `alphabetic` baseline (matches Latin/Greek/Cyrillic alphabetic floor).
    Alphabetic,
}

/// Granular script classification used for baseline table selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BaselineScript {
    #[default]
    Latin,
    Hangul,
    CjkIdeograph,
    Devanagari,
    Bengali,
    Tibetan,
    Arabic,
    Thai,
    Mathematical,
    Symbol,
}

/// Detect the [`BaselineScript`] of a Unicode scalar value.
pub const fn detect_baseline_script(ch: char) -> BaselineScript {
    let cp = ch as u32;
    match cp {
        0x1100..=0x11FF | 0x3130..=0x318F | 0xA960..=0xA97F | 0xAC00..=0xD7FF => {
            BaselineScript::Hangul
        }
        0x3000..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFFEF => {
            BaselineScript::CjkIdeograph
        }
        0x0900..=0x097F | 0xA8E0..=0xA8FF => BaselineScript::Devanagari,
        0x0980..=0x0A7F => BaselineScript::Bengali,
        0x0F00..=0x0FFF => BaselineScript::Tibetan,
        0x0600..=0x06FF | 0x0750..=0x077F | 0x08A0..=0x08FF | 0xFB50..=0xFDFF | 0xFE70..=0xFEFF => {
            BaselineScript::Arabic
        }
        0x0E00..=0x0E7F => BaselineScript::Thai,
        0x2200..=0x22FF | 0x27C0..=0x27EF | 0x2980..=0x2AFF | 0x1D400..=0x1D7FF => {
            BaselineScript::Mathematical
        }
        0x2000..=0x21FF | 0x2300..=0x27BF => BaselineScript::Symbol,
        _ => BaselineScript::Latin,
    }
}

/// Return the natural dominant [`BaselineKind`] for a [`BaselineScript`].
#[inline]
pub const fn dominant_baseline_for_script(script: BaselineScript) -> BaselineKind {
    match script {
        BaselineScript::Hangul | BaselineScript::CjkIdeograph => BaselineKind::Ideographic,
        BaselineScript::Devanagari | BaselineScript::Bengali | BaselineScript::Tibetan => {
            BaselineKind::Hanging
        }
        BaselineScript::Mathematical => BaselineKind::Mathematical,
        BaselineScript::Latin
        | BaselineScript::Arabic
        | BaselineScript::Thai
        | BaselineScript::Symbol => BaselineKind::Roman,
    }
}

/// Vertical baseline table for a font/script expressed in **Y-up em units** relative to
/// that font's own `Roman` baseline (`+` = above Roman baseline, `-` = below Roman baseline).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScriptBaselineMetrics {
    /// Typographic ascent above Roman baseline (em, `> 0.0`).
    pub ascent_em: f64,
    /// Typographic descent below Roman baseline (em, `> 0.0` magnitude).
    pub descent_em: f64,
    /// Roman baseline offset (typically `0.0`).
    pub roman_em: f64,
    /// Alphabetic baseline offset (typically `0.0`, can differ slightly on specialized fonts).
    pub alphabetic_em: f64,
    /// Ideographic bottom-of-em-box baseline (typically `-0.12` for CJK/Hangul).
    pub ideographic_em: f64,
    /// Hanging top-bar baseline (typically `+0.74` for Devanagari shirorekha, `+0.72` for Latin/CJK).
    pub hanging_em: f64,
    /// Central vertical midpoint of the em-box (`(ascent_em - descent_em) * 0.5` or `+0.38`).
    pub central_em: f64,
    /// Mathematical operator axis (`+0.32` for standard math/Latin, `+0.35` for CJK).
    pub mathematical_em: f64,
}

impl Default for ScriptBaselineMetrics {
    fn default() -> Self {
        Self::for_script(BaselineScript::Latin)
    }
}

impl ScriptBaselineMetrics {
    /// Synthesize canonical OpenType `BASE`-calibrated baseline offsets for `script`.
    pub const fn for_script(script: BaselineScript) -> Self {
        match script {
            BaselineScript::Hangul | BaselineScript::CjkIdeograph => Self {
                ascent_em: 0.88,
                descent_em: 0.12,
                roman_em: 0.0,
                alphabetic_em: 0.0,
                ideographic_em: -0.12,
                hanging_em: 0.72,
                central_em: 0.38,
                mathematical_em: 0.35,
            },
            BaselineScript::Devanagari | BaselineScript::Bengali => Self {
                ascent_em: 0.92,
                descent_em: 0.24,
                roman_em: 0.0,
                alphabetic_em: 0.0,
                ideographic_em: -0.16,
                hanging_em: 0.74,
                central_em: 0.34,
                mathematical_em: 0.32,
            },
            BaselineScript::Tibetan => Self {
                ascent_em: 0.94,
                descent_em: 0.32,
                roman_em: 0.0,
                alphabetic_em: 0.0,
                ideographic_em: -0.18,
                hanging_em: 0.78,
                central_em: 0.31,
                mathematical_em: 0.32,
            },
            BaselineScript::Mathematical => Self {
                ascent_em: 0.88,
                descent_em: 0.22,
                roman_em: 0.0,
                alphabetic_em: 0.0,
                ideographic_em: -0.14,
                hanging_em: 0.72,
                central_em: 0.33,
                mathematical_em: 0.32,
            },
            BaselineScript::Arabic => Self {
                ascent_em: 0.92,
                descent_em: 0.28,
                roman_em: 0.0,
                alphabetic_em: 0.0,
                ideographic_em: -0.16,
                hanging_em: 0.70,
                central_em: 0.32,
                mathematical_em: 0.30,
            },
            BaselineScript::Thai => Self {
                ascent_em: 0.96,
                descent_em: 0.26,
                roman_em: 0.0,
                alphabetic_em: 0.0,
                ideographic_em: -0.15,
                hanging_em: 0.70,
                central_em: 0.35,
                mathematical_em: 0.30,
            },
            BaselineScript::Latin | BaselineScript::Symbol => Self {
                ascent_em: 0.89,
                descent_em: 0.21,
                roman_em: 0.0,
                alphabetic_em: 0.0,
                ideographic_em: -0.14,
                hanging_em: 0.72,
                central_em: 0.34,
                mathematical_em: 0.30,
            },
        }
    }

    /// Derive baseline metrics from live [`OpenTypeFontMetrics`] combined with a [`BaselineScript`].
    pub fn from_opentype(metrics: &OpenTypeFontMetrics, script: BaselineScript) -> Self {
        let base = Self::for_script(script);
        let asc = metrics.ascender_ratio.clamp(0.70, 1.05);
        let desc = (-metrics.descender_ratio).clamp(0.10, 0.38);
        let ideo = match script {
            BaselineScript::Hangul | BaselineScript::CjkIdeograph => -desc.min(0.16),
            _ => base.ideographic_em,
        };
        let central = (asc + ideo) * 0.5;
        let hanging = match script {
            BaselineScript::Devanagari | BaselineScript::Bengali => (asc * 0.80).clamp(0.68, 0.84),
            BaselineScript::Tibetan => (asc * 0.83).clamp(0.72, 0.88),
            _ => (asc * 0.80).clamp(0.65, 0.80),
        };
        Self {
            ascent_em: asc,
            descent_em: desc,
            roman_em: 0.0,
            alphabetic_em: 0.0,
            ideographic_em: ideo,
            hanging_em: hanging,
            central_em: central,
            mathematical_em: base.mathematical_em,
        }
    }

    /// Derive baseline metrics from a [`FontCategory`] fallback when no parsed face is supplied.
    pub fn from_font_category(category: FontCategory, script: BaselineScript) -> Self {
        let ot = OpenTypeFontMetrics::fallback_for(category);
        Self::from_opentype(&ot, script)
    }

    /// Return the Y-up offset in em units for `kind` relative to this font's Roman baseline.
    #[inline]
    pub const fn offset_em(&self, kind: BaselineKind) -> f64 {
        match kind {
            BaselineKind::Roman => self.roman_em,
            BaselineKind::Alphabetic => self.alphabetic_em,
            BaselineKind::Ideographic => self.ideographic_em,
            BaselineKind::Hanging => self.hanging_em,
            BaselineKind::Central => self.central_em,
            BaselineKind::Mathematical => self.mathematical_em,
        }
    }

    /// Return the Y-up offset in CSS px for `kind` at `font_size_px`.
    #[inline]
    pub fn offset_px(&self, kind: BaselineKind, font_size_px: f64) -> f64 {
        self.offset_em(kind) * font_size_px.max(0.0)
    }
}

/// Optional vertical script-shift (superscript / subscript / Hancom `char_offset_percent`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum VerticalScriptShift {
    #[default]
    Normal,
    /// Raise run as a superscript (default ~`35%` of line dominant em upward).
    Superscript,
    /// Lower run as a subscript (default ~`20%` of line dominant em downward).
    Subscript,
    /// Explicit vertical offset in percent of the run's font size (`+` = raise upward, `-` = lower).
    OffsetPercent(f64),
    /// Explicit vertical shift directly in Y-down CSS px (`-` = upward, `+` = downward).
    ExactPx(f64),
}

/// Input specification for one styled text run participating on a multi-script line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaselineRunSpec {
    pub script: BaselineScript,
    pub font_size_px: f64,
    pub metrics: ScriptBaselineMetrics,
    /// Optional explicit alignment baseline override (`None` = use script's natural baseline
    /// or line dominant baseline depending on script family).
    pub alignment_baseline: Option<BaselineKind>,
    pub script_shift: VerticalScriptShift,
}

impl BaselineRunSpec {
    /// Construct a run spec from `script` and font size in CSS px using canonical script metrics.
    pub fn new(script: BaselineScript, font_size_px: f64) -> Self {
        Self {
            script,
            font_size_px: font_size_px.max(1.0),
            metrics: ScriptBaselineMetrics::for_script(script),
            alignment_baseline: None,
            script_shift: VerticalScriptShift::Normal,
        }
    }

    /// Construct a run spec from `script` and typographic points (`1 pt = 4/3 px` at 96 DPI).
    pub fn from_pt(script: BaselineScript, font_size_pt: f64) -> Self {
        Self::new(script, font_size_pt * (96.0 / 72.0))
    }

    /// Attach an explicit [`BaselineKind`] alignment override.
    pub const fn with_alignment(mut self, baseline: BaselineKind) -> Self {
        self.alignment_baseline = Some(baseline);
        self
    }

    /// Attach a [`VerticalScriptShift`] (e.g. `Superscript` or `Subscript`).
    pub const fn with_shift(mut self, shift: VerticalScriptShift) -> Self {
        self.script_shift = shift;
        self
    }

    /// Attach custom [`OpenTypeFontMetrics`].
    pub fn with_opentype_metrics(mut self, ot: &OpenTypeFontMetrics) -> Self {
        self.metrics = ScriptBaselineMetrics::from_opentype(ot, self.script);
        self
    }
}

/// Resolved vertical alignment geometry for a single run on a multi-script line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignedBaselineRun {
    pub run_index: usize,
    pub script: BaselineScript,
    pub font_size_px: f64,
    /// Baseline kind that was matched between this run and the line's baseline table.
    pub alignment_baseline: BaselineKind,
    /// Net Y-down shift from the line's Roman baseline to this run's Roman baseline (px).
    /// Negative = raised upward; positive = lowered downward.
    pub baseline_shift_px: f64,
    /// Distance above the line's Roman baseline occupied by this run's top edge (`>= 0.0` when above).
    pub visual_ascent_px: f64,
    /// Distance below the line's Roman baseline occupied by this run's bottom edge (`>= 0.0` when below).
    pub visual_descent_px: f64,
}

/// Complete multi-script baseline alignment solution for a visual line.
#[derive(Debug, Clone, PartialEq)]
pub struct LineBaselineSolution {
    pub dominant_baseline: BaselineKind,
    pub dominant_font_size_px: f64,
    pub dominant_metrics: ScriptBaselineMetrics,
    pub runs: Vec<AlignedBaselineRun>,
    /// Maximum ascent above the line's Roman baseline across all runs (px).
    pub max_ascent_px: f64,
    /// Maximum descent below the line's Roman baseline across all runs (px).
    pub max_descent_px: f64,
    /// Total unclipped line height (`max_ascent_px + max_descent_px`).
    pub total_line_height_px: f64,
}

/// Choose the alignment baseline for `run` given the line's `dominant_baseline`.
#[inline]
pub const fn resolve_run_alignment_baseline(
    run: &BaselineRunSpec,
    dominant_baseline: BaselineKind,
) -> BaselineKind {
    if let Some(explicit) = run.alignment_baseline {
        return explicit;
    }
    match run.script {
        // Indic/Tibetan hanging scripts align their shirorekha bar to the line's Hanging baseline!
        BaselineScript::Devanagari | BaselineScript::Bengali | BaselineScript::Tibetan => {
            BaselineKind::Hanging
        }
        // Mathematical runs align on the Mathematical operator axis.
        BaselineScript::Mathematical => BaselineKind::Mathematical,
        // Hangul & CJK ideographs align on Ideographic unless the line itself is Central.
        BaselineScript::Hangul | BaselineScript::CjkIdeograph => match dominant_baseline {
            BaselineKind::Central => BaselineKind::Central,
            _ => BaselineKind::Ideographic,
        },
        // Latin / Arabic / Thai / Symbol align on Roman/Alphabetic unless line is Central.
        BaselineScript::Latin
        | BaselineScript::Arabic
        | BaselineScript::Thai
        | BaselineScript::Symbol => match dominant_baseline {
            BaselineKind::Central => BaselineKind::Central,
            BaselineKind::Alphabetic => BaselineKind::Alphabetic,
            _ => BaselineKind::Roman,
        },
    }
}

/// Compute the exact Y-down vertical baseline shift (px) for `run` relative to a line with
/// `(dominant_baseline, dominant_font_size_px, dominant_metrics)`.
///
/// Formula (verified in Y-down coordinates):
/// - On the line, baseline `B` sits at Y-up height `line_b = dominant_metrics.offset_px(B, dominant_fs)`.
/// - On the run, baseline `B` sits at Y-up height `run_b = run.metrics.offset_px(B, run.font_size_px)`.
/// - Matching `run_roman_y_up + run_b == line_b` gives `run_roman_y_up = line_b - run_b`.
/// - Converting Y-up to Y-down (`shift_y_down = -run_roman_y_up`) yields `run_b - line_b`,
///   plus any explicit `script_shift` (superscript raises negative, subscript lowers positive).
pub fn compute_run_baseline_shift_px(
    run: &BaselineRunSpec,
    dominant_baseline: BaselineKind,
    dominant_font_size_px: f64,
    dominant_metrics: &ScriptBaselineMetrics,
) -> (BaselineKind, f64) {
    let align_kind = resolve_run_alignment_baseline(run, dominant_baseline);
    let dom_fs = dominant_font_size_px.max(1.0);
    let line_b_up = dominant_metrics.offset_px(align_kind, dom_fs);
    let run_b_up = run.metrics.offset_px(align_kind, run.font_size_px);

    // Base alignment shift in Y-down coordinates
    let base_shift = run_b_up - line_b_up;

    // Additional superscript / subscript / custom offset in Y-down coordinates
    let extra_shift = match run.script_shift {
        VerticalScriptShift::Normal => 0.0,
        VerticalScriptShift::Superscript => -dom_fs * 0.38,
        VerticalScriptShift::Subscript => dom_fs * 0.20,
        VerticalScriptShift::OffsetPercent(pct) => {
            -(pct.clamp(-200.0, 200.0) / 100.0) * run.font_size_px
        }
        VerticalScriptShift::ExactPx(px) => px,
    };

    (align_kind, base_shift + extra_shift)
}

/// Solve multi-script baseline alignment across all runs on a line.
///
/// `dominant_baseline` selects the line's primary baseline table (e.g. `BaselineKind::Ideographic`
/// for a Korean body paragraph, `BaselineKind::Roman` for English, `BaselineKind::Hanging` for
/// Devanagari). `dominant_font_size_px` and `dominant_metrics` represent the paragraph's base
/// run font (typically the dominant body font such as 12pt Hangul).
pub fn solve_line_baselines(
    runs: &[BaselineRunSpec],
    dominant_baseline: BaselineKind,
    dominant_font_size_px: f64,
    dominant_metrics: ScriptBaselineMetrics,
) -> LineBaselineSolution {
    let dom_fs = dominant_font_size_px.max(1.0);
    let mut aligned = Vec::with_capacity(runs.len());
    let mut max_ascent = dominant_metrics.ascent_em * dom_fs;
    let mut max_descent = dominant_metrics.descent_em * dom_fs;

    for (idx, run) in runs.iter().enumerate() {
        let (alignment_baseline, baseline_shift_px) =
            compute_run_baseline_shift_px(run, dominant_baseline, dom_fs, &dominant_metrics);

        let run_asc = run.metrics.ascent_em * run.font_size_px;
        let run_desc = run.metrics.descent_em * run.font_size_px;

        // In Y-down coordinates relative to line Roman baseline (y = 0):
        // top of run = baseline_shift_px - run_asc   -> distance above y=0 is (run_asc - baseline_shift_px)
        // bottom of run = baseline_shift_px + run_desc -> distance below y=0 is (run_desc + baseline_shift_px)
        let visual_ascent_px = (run_asc - baseline_shift_px).max(0.0);
        let visual_descent_px = (run_desc + baseline_shift_px).max(0.0);

        max_ascent = max_ascent.max(visual_ascent_px);
        max_descent = max_descent.max(visual_descent_px);

        aligned.push(AlignedBaselineRun {
            run_index: idx,
            script: run.script,
            font_size_px: run.font_size_px,
            alignment_baseline,
            baseline_shift_px,
            visual_ascent_px,
            visual_descent_px,
        });
    }

    LineBaselineSolution {
        dominant_baseline,
        dominant_font_size_px: dom_fs,
        dominant_metrics,
        runs: aligned,
        max_ascent_px: max_ascent,
        max_descent_px: max_descent,
        total_line_height_px: max_ascent + max_descent,
    }
}

/// Snap a line's vertical baseline Y coordinate downward onto the next rhythmic page baseline
/// grid multiple (`grid_origin_y + k * grid_step_px`). Returns `y_px` unchanged if `grid_step_px <= 0`.
#[inline]
pub fn snap_to_baseline_grid(y_px: f64, grid_origin_y: f64, grid_step_px: f64) -> f64 {
    if grid_step_px <= 1e-6 {
        return y_px;
    }
    let rel = y_px - grid_origin_y;
    let steps = (rel / grid_step_px - 1e-9).ceil();
    grid_origin_y + steps * grid_step_px
}
