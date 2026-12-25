//! CMYK Print Prepress Analyzer, Ink-Limit Clamper, Pure-K Text Enforcer,
//! Overprint/Knockout Simulator, and 4-Plate Separation Preview Generator.
//!
//! Designed for offset & digital press workflows including crisp Korean Hangul typography
//! (preventing 4-plate misregistration haloes on fine strokes by enforcing pure `K=100%` text
//! while preserving rich black for large photographic/graphic areas).

use crate::model::color::{Cmyk, Color32};
use serde::{Deserialize, Serialize};

/// FOGRA39 / GRACoL coated sheetfed Total Area Coverage (TAC) limit (`300%`).
pub const TAC_LIMIT_COATED_SHEETFED: f64 = 300.0;
/// Uncoated / web offset Total Area Coverage (TAC) limit (`280%`).
pub const TAC_LIMIT_UNCOATED_WEB: f64 = 280.0;
/// Newsprint coldset web offset Total Area Coverage (TAC) limit (`240%`).
pub const TAC_LIMIT_NEWSPRINT: f64 = 240.0;

// ── Total Area Coverage (TAC) Analysis & Clamping ───────────────────────────

/// Compute Total Area Coverage (`TAC`) in percent (`0.0..=400.0`) as `(C + M + Y + K) * 100`.
#[inline]
pub fn tac_percent(cmyk: Cmyk) -> f64 {
    (cmyk.c.clamp(0.0, 1.0)
        + cmyk.m.clamp(0.0, 1.0)
        + cmyk.y.clamp(0.0, 1.0)
        + cmyk.k.clamp(0.0, 1.0))
        * 100.0
}

/// Clamp a CMYK color's Total Area Coverage to `<= max_tac_percent` (e.g. `300.0` or `280.0`).
///
/// Uses a two-stage print-accurate reduction:
/// 1. **GCR substitution**: transfers common neutral CMY ink into K (reducing TAC by 2 units per
///    unit shifted while preserving perceived neutral density and hue).
/// 2. **Proportional CMY scaling**: if ink still exceeds the limit, scales `(C, M, Y)` uniformly
///    to fit the remaining ink budget below `K` (or clamps `K` itself if `max_tac_percent < K * 100`).
pub fn clamp_tac(cmyk: Cmyk, max_tac_percent: f64) -> Cmyk {
    let limit = (max_tac_percent / 100.0).clamp(0.0, 4.0);
    let mut c = cmyk.c.clamp(0.0, 1.0);
    let mut m = cmyk.m.clamp(0.0, 1.0);
    let mut y = cmyk.y.clamp(0.0, 1.0);
    let mut k = cmyk.k.clamp(0.0, 1.0);

    let sum = c + m + y + k;
    if sum <= limit {
        return Cmyk::new(c, m, y, k);
    }

    // Stage 1: Gray Component Replacement (C,M,Y -> K reduces sum by 2*u).
    let common = c.min(m).min(y);
    let max_shift = common.min(1.0 - k);
    let needed_shift = (sum - limit) * 0.5;
    let shift = needed_shift.clamp(0.0, max_shift);
    c -= shift;
    m -= shift;
    y -= shift;
    k += shift;

    // Stage 2: Proportional CMY reduction within remaining ink budget.
    let new_sum = c + m + y + k;
    if new_sum > limit {
        if limit <= k {
            c = 0.0;
            m = 0.0;
            y = 0.0;
            k = limit.clamp(0.0, 1.0);
        } else {
            let cmy_sum = c + m + y;
            let cmy_budget = (limit - k).max(0.0);
            if cmy_sum > 1e-12 {
                let scale = (cmy_budget / cmy_sum).clamp(0.0, 1.0);
                c *= scale;
                m *= scale;
                y *= scale;
            }
        }
    }

    Cmyk::new(c, m, y, k)
}

/// Clamp every pixel in a CMYK buffer to `<= max_tac_percent`, returning the count of modified pixels.
pub fn clamp_tac_buffer(cmyk_buf: &mut [Cmyk], max_tac_percent: f64) -> usize {
    let mut clamped_count = 0usize;
    for px in cmyk_buf.iter_mut() {
        if tac_percent(*px) > max_tac_percent + 1e-9 {
            *px = clamp_tac(*px, max_tac_percent);
            clamped_count += 1;
        }
    }
    clamped_count
}

/// Summary report from Total Area Coverage prepress analysis.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TacReport {
    pub width: usize,
    pub height: usize,
    pub max_tac_limit: f64,
    pub peak_tac: f64,
    pub mean_tac: f64,
    pub exceeding_pixel_count: usize,
    pub exceeding_ratio: f64,
    pub max_excess_tac: f64,
}

impl TacReport {
    /// Returns `true` when zero pixels exceed the configured TAC ink limit.
    #[inline]
    pub const fn is_compliant(&self) -> bool {
        self.exceeding_pixel_count == 0
    }
}

/// Analyze a CMYK raster buffer (`width * height`) against `max_tac_percent`.
pub fn analyze_tac(
    cmyk_buf: &[Cmyk],
    width: usize,
    height: usize,
    max_tac_percent: f64,
) -> TacReport {
    let count = width.saturating_mul(height).min(cmyk_buf.len());
    if count == 0 {
        return TacReport {
            width,
            height,
            max_tac_limit: max_tac_percent,
            peak_tac: 0.0,
            mean_tac: 0.0,
            exceeding_pixel_count: 0,
            exceeding_ratio: 0.0,
            max_excess_tac: 0.0,
        };
    }

    let mut peak = 0.0f64;
    let mut sum = 0.0f64;
    let mut exceeding = 0usize;
    for &px in &cmyk_buf[..count] {
        let t = tac_percent(px);
        if t > peak {
            peak = t;
        }
        sum += t;
        if t > max_tac_percent + 1e-9 {
            exceeding += 1;
        }
    }

    TacReport {
        width,
        height,
        max_tac_limit: max_tac_percent,
        peak_tac: peak,
        mean_tac: sum / count as f64,
        exceeding_pixel_count: exceeding,
        exceeding_ratio: exceeding as f64 / count as f64,
        max_excess_tac: (peak - max_tac_percent).max(0.0),
    }
}

/// Render an RGBA8 prepress TAC diagnostic heatmap (`width * height * 4` bytes).
///
/// - **Safe (`<= 85%` of limit)**: neutral grayscale ink density preview
/// - **Warning (`85%..=100%` of limit)**: yellow-to-orange caution ramp
/// - **Exceeding (`> limit`)**: high-visibility magenta-to-crimson alert ramp
pub fn render_tac_heatmap_rgba8(
    cmyk_buf: &[Cmyk],
    width: usize,
    height: usize,
    max_tac_percent: f64,
) -> Vec<u8> {
    let count = width.saturating_mul(height).min(cmyk_buf.len());
    let mut out = Vec::with_capacity(count * 4);
    let warn_start = max_tac_percent * 0.85;

    for &px in &cmyk_buf[..count] {
        let tac = tac_percent(px);
        let (r, g, b) = if tac > max_tac_percent + 1e-9 {
            // Exceeding limit: bright magenta (255, 0, 220) -> pure red (255, 0, 0) as excess grows.
            let t = ((tac - max_tac_percent) / (400.0 - max_tac_percent).max(1.0)).clamp(0.0, 1.0);
            let b_ch = ((1.0 - t) * 220.0).round() as u8;
            (255u8, 0u8, b_ch)
        } else if tac >= warn_start && max_tac_percent > 1e-6 {
            // Warning zone: soft yellow (255, 235, 64) -> orange (255, 140, 0).
            let t = ((tac - warn_start) / (max_tac_percent - warn_start).max(1e-6)).clamp(0.0, 1.0);
            let g_ch = (235.0 - 95.0 * t).round() as u8;
            let b_ch = (64.0 * (1.0 - t)).round() as u8;
            (255u8, g_ch, b_ch)
        } else {
            // Safe zone: clean grayscale preview (white = 0% ink, dark gray = 85% of limit).
            let density = (tac / warn_start.max(1.0)).clamp(0.0, 1.0);
            let lum = (245.0 - 165.0 * density).round() as u8;
            (lum, lum, lum)
        };
        out.extend_from_slice(&[r, g, b, 255]);
    }
    out
}

// ── Rich-Black vs Pure-K (K=100%) Text Enforcement ──────────────────────────

/// Print black ink build preset.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum BlackPolicy {
    /// Crisp single-plate black (`C=0, M=0, Y=0, K=1.0`, TAC 100%) — mandatory for body text & fine Hangul strokes.
    PureK,
    /// Standard offset rich black (`C=40%, M=30%, Y=30%, K=100%`, TAC 200%) for solid graphic areas.
    RichBlackStandard,
    /// Deep coated rich black (`C=60%, M=40%, Y=40%, K=100%`, TAC 240%) for heavy display backgrounds.
    RichBlackDeep,
    /// Custom CMYK black recipe.
    Custom(Cmyk),
}

/// Build the target [`Cmyk`] color for a [`BlackPolicy`].
#[inline]
pub fn build_rich_black(policy: BlackPolicy) -> Cmyk {
    match policy {
        BlackPolicy::PureK => Cmyk::new(0.0, 0.0, 0.0, 1.0),
        BlackPolicy::RichBlackStandard => Cmyk::new(0.40, 0.30, 0.30, 1.0),
        BlackPolicy::RichBlackDeep => Cmyk::new(0.60, 0.40, 0.40, 1.0),
        BlackPolicy::Custom(c) => c,
    }
}

/// Diagnostic classification of a CMYK pixel's black build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BlackClassification {
    /// Not a dark/black color.
    NonBlack,
    /// Clean single-plate black (`C ≈ 0, M ≈ 0, Y ≈ 0, K >= 0.85`).
    PureK,
    /// Intentional rich black (`K >= 0.85` supported by controlled CMY undercolor).
    RichBlack,
    /// Problematic 4-color registration black or excessive CMY-heavy black (TAC > 300% or high CMY with low K).
    FourColorBlack,
}

/// Classify a CMYK pixel into `NonBlack`, `PureK`, `RichBlack`, or `FourColorBlack`.
pub fn classify_black(cmyk: Cmyk) -> BlackClassification {
    let cmy_sum = cmyk.c + cmyk.m + cmyk.y;
    let cmy_avg = cmy_sum / 3.0;
    let darkness = 1.0 - (1.0 - cmy_avg) * (1.0 - cmyk.k);
    if darkness < 0.80 {
        return BlackClassification::NonBlack;
    }
    let chroma = cmyk.c.max(cmyk.m).max(cmyk.y) - cmyk.c.min(cmyk.m).min(cmyk.y);
    if chroma > 0.25 {
        return BlackClassification::NonBlack;
    }
    if cmy_sum <= 0.01 && cmyk.k >= 0.80 {
        BlackClassification::PureK
    } else if tac_percent(cmyk) > 300.0 || cmyk.k < 0.75 {
        BlackClassification::FourColorBlack
    } else {
        BlackClassification::RichBlack
    }
}

/// Configuration for automatic Pure-K (`C=0, M=0, Y=0, K=100%`) typography enforcement.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PureKTextConfig {
    /// Maximum tolerated CMY spread (`max(C,M,Y) - min(C,M,Y)`) for a pixel to be treated as neutral black/gray.
    pub max_chroma: f64,
    /// Minimum effective neutral darkness (`0.0..=1.0`) required to snap to K-only ink.
    pub min_darkness: f64,
    /// Effective darkness at or above which the color snaps directly to solid `K = 1.0` (`100%`).
    pub snap_full_black_threshold: f64,
    /// If `true`, dark neutral grays between `min_darkness` and `snap_full_black_threshold`
    /// are also converted to single-plate `(0, 0, 0, k)` for crisp captions/footnotes.
    pub preserve_dark_gray_as_k_only: bool,
}

impl Default for PureKTextConfig {
    fn default() -> Self {
        Self {
            max_chroma: 0.14,
            min_darkness: 0.78,
            snap_full_black_threshold: 0.90,
            preserve_dark_gray_as_k_only: true,
        }
    }
}

/// Convert any rich-black or 4-color-black CMYK value directly into its equivalent single-plate K value.
#[inline]
pub fn convert_rich_black_to_pure_k(cmyk: Cmyk) -> Cmyk {
    let cmy_avg = (cmyk.c + cmyk.m + cmyk.y) / 3.0;
    let darkness = (1.0 - (1.0 - cmy_avg) * (1.0 - cmyk.k)).clamp(0.0, 1.0);
    Cmyk::new(0.0, 0.0, 0.0, darkness)
}

/// Enforce pure-K (`K=100%` or K-only) ink on neutral dark text colors so fine Korean/Latin
/// typography prints exclusively on the black plate with zero 4-color misregistration fringing.
///
/// Chromatic text colors (e.g., red headings or navy hyperlinks) are returned untouched.
pub fn enforce_pure_k_text(cmyk: Cmyk, config: &PureKTextConfig) -> Cmyk {
    let cmy_max = cmyk.c.max(cmyk.m).max(cmyk.y);
    let cmy_min = cmyk.c.min(cmyk.m).min(cmyk.y);
    let chroma = cmy_max - cmy_min;
    if chroma > config.max_chroma {
        return cmyk;
    }

    let cmy_avg = (cmyk.c + cmyk.m + cmyk.y) / 3.0;
    let darkness = (1.0 - (1.0 - cmy_avg) * (1.0 - cmyk.k)).clamp(0.0, 1.0);
    if darkness >= config.snap_full_black_threshold {
        return Cmyk::new(0.0, 0.0, 0.0, 1.0);
    }
    if config.preserve_dark_gray_as_k_only && darkness >= config.min_darkness {
        return Cmyk::new(0.0, 0.0, 0.0, darkness);
    }
    cmyk
}

/// Enforce pure-K text using both the original sRGB source color and its ICC-separated CMYK color.
///
/// When `rgb` is near-neutral dark black (e.g. `#000000`..`#262626`), forces exact `C=0, M=0, Y=0, K=1.0`
/// even if the ICC CMYK profile produced a slight chromatic cast in deep shadows.
pub fn enforce_pure_k_text_from_rgb(rgb: Color32, cmyk: Cmyk, config: &PureKTextConfig) -> Cmyk {
    let (r, g, b, _) = rgb.to_rgba_f64();
    let rgb_chroma = r.max(g).max(b) - r.min(g).min(b);
    let darkness = 1.0 - (0.2126 * r + 0.7152 * g + 0.0722 * b);
    if rgb_chroma <= config.max_chroma {
        if darkness >= config.snap_full_black_threshold {
            return Cmyk::new(0.0, 0.0, 0.0, 1.0);
        }
        if config.preserve_dark_gray_as_k_only && darkness >= config.min_darkness {
            return Cmyk::new(0.0, 0.0, 0.0, darkness.clamp(0.0, 1.0));
        }
    }
    enforce_pure_k_text(cmyk, config)
}

/// Enforce pure-K text selectively on pixels marked in `text_mask` (`mask[i] > 0`), leaving
/// non-text photographic and graphic areas (including rich black backgrounds) untouched.
///
/// Returns the number of text pixels converted to pure-K.
pub fn enforce_pure_k_text_buffer(
    cmyk_buf: &mut [Cmyk],
    text_mask: &[u8],
    config: &PureKTextConfig,
) -> usize {
    let mut converted = 0usize;
    for (px, &mask) in cmyk_buf.iter_mut().zip(text_mask.iter()) {
        if mask == 0 {
            continue;
        }
        let orig = *px;
        let next = enforce_pure_k_text(orig, config);
        if (next.c - orig.c).abs() > 1e-6
            || (next.m - orig.m).abs() > 1e-6
            || (next.y - orig.y).abs() > 1e-6
            || (next.k - orig.k).abs() > 1e-6
        {
            *px = next;
            converted += 1;
        }
    }
    converted
}

// ── Overprint / Knockout Simulation ─────────────────────────────────────────

/// PDF / PostScript CMYK overprint compositing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum OverprintMode {
    /// Standard knockout: foreground ink knocks out all 4 background plates (`OP = false`).
    #[default]
    Knockout,
    /// PDF Non-Zero Overprint (`OP = true, OPM = 1`): foreground plates equal to `0%` leave the
    /// underlying background plate untouched (standard press rule for `K=100%` text overprint).
    OverprintNonZero,
    /// Physical subtractive ink overprinting (`1 - (1 - bg) * (1 - fg * alpha)` on every plate).
    OverprintSubtractive,
}

/// Simulate CMYK overprint or knockout compositing of `foreground` (with coverage `fg_alpha` in `0..=1`)
/// over `background`.
pub fn simulate_overprint(
    background: Cmyk,
    foreground: Cmyk,
    mode: OverprintMode,
    fg_alpha: f64,
) -> Cmyk {
    let a = fg_alpha.clamp(0.0, 1.0);
    if a <= 1e-12 {
        return background;
    }
    let blend_plate = |bg: f64, fg: f64| -> f64 {
        match mode {
            OverprintMode::Knockout => bg * (1.0 - a) + fg * a,
            OverprintMode::OverprintNonZero => {
                if fg <= 1e-6 {
                    bg
                } else {
                    bg * (1.0 - a) + fg * a
                }
            }
            OverprintMode::OverprintSubtractive => 1.0 - (1.0 - bg) * (1.0 - fg * a),
        }
    };
    Cmyk::new(
        blend_plate(background.c, foreground.c),
        blend_plate(background.m, foreground.m),
        blend_plate(background.y, foreground.y),
        blend_plate(background.k, foreground.k),
    )
}

/// Composite an entire CMYK foreground layer over `background` with per-pixel 8-bit `fg_alpha`
/// using the specified [`OverprintMode`].
pub fn simulate_overprint_buffer(
    background: &[Cmyk],
    foreground: &[Cmyk],
    fg_alpha: &[u8],
    mode: OverprintMode,
) -> Vec<Cmyk> {
    let count = background.len().min(foreground.len()).min(fg_alpha.len());
    let mut out = Vec::with_capacity(count);
    for ((&bg, &fg), &alpha) in background
        .iter()
        .zip(foreground.iter())
        .zip(fg_alpha.iter())
    {
        out.push(simulate_overprint(bg, fg, mode, f64::from(alpha) / 255.0));
    }
    out
}

// ── CMYK 4-Plate Separation Preview Buffers ─────────────────────────────────

/// Visual style for rendering individual CMYK separation preview plates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SeparationPreviewStyle {
    /// Positive monochrome film separation (`white = 0% ink`, `black = 100% ink`).
    MonochromeFilm,
    /// Tinted press ink visualization (Cyan in cyan ink, Magenta in magenta, Yellow in yellow, Black in black).
    #[default]
    TintedInk,
}

/// Four RGBA8 separation plate preview buffers plus soft-proof composite and plate ink coverage stats.
#[derive(Debug, Clone, PartialEq)]
pub struct CmykSeparationBuffers {
    pub width: usize,
    pub height: usize,
    /// Cyan plate RGBA8 (`width * height * 4`).
    pub cyan: Vec<u8>,
    /// Magenta plate RGBA8 (`width * height * 4`).
    pub magenta: Vec<u8>,
    /// Yellow plate RGBA8 (`width * height * 4`).
    pub yellow: Vec<u8>,
    /// Black/Key plate RGBA8 (`width * height * 4`).
    pub black: Vec<u8>,
    /// Soft-proof composite RGBA8 combining all 4 plates.
    pub composite_proof: Vec<u8>,
    /// Mean ink coverage percentage (`0.0..=100.0`) per plate `[C, M, Y, K]`.
    pub plate_coverage_percent: [f64; 4],
}

/// Generate 4-plate CMYK separation preview RGBA8 buffers and ink-usage statistics.
pub fn generate_cmyk_separations(
    cmyk_buf: &[Cmyk],
    width: usize,
    height: usize,
    style: SeparationPreviewStyle,
) -> CmykSeparationBuffers {
    let count = width.saturating_mul(height).min(cmyk_buf.len());
    let byte_len = count * 4;
    let mut cyan = Vec::with_capacity(byte_len);
    let mut magenta = Vec::with_capacity(byte_len);
    let mut yellow = Vec::with_capacity(byte_len);
    let mut black = Vec::with_capacity(byte_len);
    let mut composite_proof = Vec::with_capacity(byte_len);

    let mut sums = [0.0f64; 4];

    for &px in &cmyk_buf[..count] {
        let c = px.c.clamp(0.0, 1.0);
        let m = px.m.clamp(0.0, 1.0);
        let y = px.y.clamp(0.0, 1.0);
        let k = px.k.clamp(0.0, 1.0);
        sums[0] += c;
        sums[1] += m;
        sums[2] += y;
        sums[3] += k;

        match style {
            SeparationPreviewStyle::MonochromeFilm => {
                let cv = ((1.0 - c) * 255.0).round() as u8;
                let mv = ((1.0 - m) * 255.0).round() as u8;
                let yv = ((1.0 - y) * 255.0).round() as u8;
                let kv = ((1.0 - k) * 255.0).round() as u8;
                cyan.extend_from_slice(&[cv, cv, cv, 255]);
                magenta.extend_from_slice(&[mv, mv, mv, 255]);
                yellow.extend_from_slice(&[yv, yv, yv, 255]);
                black.extend_from_slice(&[kv, kv, kv, 255]);
            }
            SeparationPreviewStyle::TintedInk => {
                // Cyan ink absorbs red; Magenta absorbs green; Yellow absorbs blue; Black absorbs all.
                let cr = ((1.0 - c) * 255.0).round() as u8;
                let mg = ((1.0 - m) * 255.0).round() as u8;
                let yb = ((1.0 - y) * 255.0).round() as u8;
                let kv = ((1.0 - k) * 255.0).round() as u8;
                cyan.extend_from_slice(&[cr, 255, 255, 255]);
                magenta.extend_from_slice(&[255, mg, 255, 255]);
                yellow.extend_from_slice(&[255, 255, yb, 255]);
                black.extend_from_slice(&[kv, kv, kv, 255]);
            }
        }

        let srgb = px.to_srgb();
        composite_proof.extend_from_slice(&[srgb.r(), srgb.g(), srgb.b(), 255]);
    }

    let inv = if count > 0 { 100.0 / count as f64 } else { 0.0 };
    CmykSeparationBuffers {
        width,
        height,
        cyan,
        magenta,
        yellow,
        black,
        composite_proof,
        plate_coverage_percent: [sums[0] * inv, sums[1] * inv, sums[2] * inv, sums[3] * inv],
    }
}
