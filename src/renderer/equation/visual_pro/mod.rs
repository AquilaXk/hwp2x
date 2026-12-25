//! TeX Appendix G 8-style math sizing, multi-piece optical delimiters & stereochemistry,
//! multi-line equation auto-breaking & numbering, and bilingual Korean/English math-to-speech.
//!
//! Modular architecture:
//! - [`tex_boxes`]: Exact Knuth TeX Appendix G 8-style math sizing engine, 8x8 atom spacing
//!   matrix (`Ord`/`Op`/`Bin`/`Rel`/`Open`/`Close`/`Punct`/`Inner`), italic correction, and
//!   optical super/subscript kerning.
//! - [`delimiters_pro`]: Multi-piece cubic Bezier optical delimiter assembly (10pt to 200pt)
//!   plus stereochemical 3D bond primitives (solid wedge, hashed wedge, wavy).
//! - [`alignment_pro`]: Multi-line equation auto-breaking at top-level relation/binary operators
//!   and automatic equation numbering (`(1)`, `(2.1)`) with overflow drop-down.
//! - [`accessibility_speech`]: Bilingual Korean & English math-to-speech narrator for PDF/UA
//!   `/Alt` and HTML ARIA `aria-label`.

pub mod accessibility_speech;
pub mod alignment_pro;
pub mod delimiters_pro;
pub mod tex_boxes;

#[cfg(test)]
mod tests;

pub use accessibility_speech::{
    AccessibilitySpeech, SpeechLocale, equation_accessibility_attrs, equation_to_speech,
    node_to_speech,
};
pub use alignment_pro::{
    BreakOperatorPlacement, BrokenEquationLayout, BrokenEquationLine, EqNumberCounter,
    EqNumberSide, EqNumberStyle, LineBreakConfig, NumberedEquationConfig, NumberedEquationLayout,
    break_equation_lines, break_equation_script, layout_numbered_equation,
    layout_numbered_equation_node,
};
pub use delimiters_pro::{
    DelimiterAssembly, DelimiterKind, MAX_DELIMITER_SPAN_PX, MIN_DELIMITER_SPAN_PX,
    MULTI_PIECE_THRESHOLD_PX, StereoBondKind, StereoBondSpec, assemble_horizontal_brace,
    assemble_radical, assemble_vertical_delimiter, draw_stereo_bond, draw_tetrahedral_center,
    optical_stroke_width, pt_to_px,
};
pub use tex_boxes::{
    MathAtomClass, MathStyle, Muskip, SubSupInput, SubSupPlacement, TexMathMetrics, atom_spacing,
    classify_eq_node, classify_symbol, compute_subsup_placement, italic_correction_em,
    layout_equation_tex, layout_node_tex, optical_script_kern_em, resolve_atom_classes,
};
