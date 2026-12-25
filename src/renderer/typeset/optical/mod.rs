//! Optical Micro-Typography Engine (Wave 17).
//!
//! Modular architecture:
//! - [`protrusion`]: Optical Margin Alignment (Protrusion) tables & solver for both Latin
//!   (`-.,;:'"!?)»`) and CJK/Korean (`「」『』（）【】《》〈〉。、，．`) margin hanging.
//! - [`expansion`]: Hz-Program font micro-expansion solver (`±2%` discrete `0.25%` steps)
//!   minimizing justification whitespace rivers while honoring per-script stretchability weights.
//! - [`kerning_pairs`]: Built-in optical kerning pair matrix (Latin + CJK/Hangul-Punctuation)
//!   bit-packed into a compact sorted `(u32, i16)` binary-search table.
//! - [`baseline_grid`]: Multi-script baseline alignment engine (`Roman`, `Ideographic`,
//!   `Hanging`, `Central`, `Mathematical`, `Alphabetic`) and rhythmic baseline grid snapping.
//! - [`ruby_adv`]: Advanced Group, Mono, and Jukugo Ruby (`그룹/모노/숙어 덧말`) solver
//!   implementing JLREQ/KLREQ `0.5em` overhang rules over adjacent Hiragana/Hangul/punctuation.

pub mod baseline_grid;
pub mod expansion;
pub mod kerning_pairs;
pub mod protrusion;
pub mod ruby_adv;

#[cfg(test)]
mod tests;

pub use baseline_grid::{
    AlignedBaselineRun, BaselineKind, BaselineRunSpec, BaselineScript, LineBaselineSolution,
    ScriptBaselineMetrics, VerticalScriptShift, compute_run_baseline_shift_px,
    detect_baseline_script, dominant_baseline_for_script, resolve_run_alignment_baseline,
    snap_to_baseline_grid, solve_line_baselines,
};
pub use expansion::{
    HZ_DEFAULT_MAX_SHRINK_PERCENT, HZ_DEFAULT_MAX_STRETCH_PERCENT, HZ_DEFAULT_STEP_PERCENT,
    HzConfig, HzGlyphInput, HzGlyphScale, HzLineSolution, HzStretchWeights, StretchClass,
    apply_hz_to_clusters, classify_stretch_class, quantize_hz_step, solve_hz_expansion,
};
pub use kerning_pairs::{
    CLASS_CJK_IDEOGRAPH, CLASS_HANGUL_SYLLABLE, CLASS_KANA, OPTICAL_KERNING_PAIRS,
    OpticalKerningTable, binary_search_kerning_slice, char_to_class_token, char_to_exact_token,
    lookup_kerning_in_slice, lookup_optical_kerning_milli_em, lookup_optical_kerning_px,
    pack_kerning_key, unpack_kerning_key,
};
pub use protrusion::{
    LineProtrusionSolution, ProtrusionConfig, ProtrusionFactor, ProtrusionPreset, ProtrusionSide,
    apply_protrusion_to_positions, lookup_protrusion, protrusion_px, solve_clusters_protrusion,
    solve_line_protrusion,
};
pub use ruby_adv::{
    AdvancedRubyConfig, AdvancedRubyLayout, DEFAULT_MAX_RUBY_OVERHANG_EM, OverhangContext,
    PositionedRubySegment, RubyMode, RubyNeighbor, RubyNeighborKind, RubyPairInput,
    classify_ruby_neighbor, solve_advanced_ruby,
};

use crate::renderer::typeset::script::ShapedCluster;

/// Combined configuration for running the optical micro-typography pass over a line.
#[derive(Debug, Clone, PartialEq)]
pub struct OpticalLineConfig {
    pub enable_kerning: bool,
    pub kerning_strength: f64,
    pub force_all_kerning: bool,
    pub protrusion: ProtrusionConfig,
    pub hz: HzConfig,
}

impl Default for OpticalLineConfig {
    fn default() -> Self {
        Self {
            enable_kerning: true,
            kerning_strength: 1.0,
            force_all_kerning: false,
            protrusion: ProtrusionConfig::standard(),
            hz: HzConfig::standard(),
        }
    }
}

/// Summary outcome of running optical kerning, margin protrusion, and Hz micro-expansion on a line.
#[derive(Debug, Clone, PartialEq)]
pub struct OpticalLineOutcome {
    pub kerning_delta_px: f64,
    pub protrusion: LineProtrusionSolution,
    pub hz: HzLineSolution,
}

/// Apply optical pair kerning, margin protrusion evaluation, and Hz font micro-expansion to
/// a line's [`ShapedCluster`] slice in sequence.
pub fn apply_optical_line_pass(
    clusters: &mut [ShapedCluster],
    slot_x: f64,
    available_width_px: f64,
    table: &OpticalKerningTable,
    config: &OpticalLineConfig,
) -> OpticalLineOutcome {
    let kerning_delta_px = if config.enable_kerning {
        table.apply_to_clusters(clusters, config.kerning_strength, config.force_all_kerning)
    } else {
        0.0
    };

    let protrusion =
        solve_clusters_protrusion(clusters, slot_x, available_width_px, &config.protrusion);
    let hz = apply_hz_to_clusters(clusters, protrusion.effective_target_width_px, &config.hz);

    OpticalLineOutcome {
        kerning_delta_px,
        protrusion,
        hz,
    }
}
