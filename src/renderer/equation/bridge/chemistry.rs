//! Chemical formula & reaction parser/formatter and molecular ring `VectorPath` layout.
//!
//! Supports:
//! - Chemical formulas (`H_2SO_4`, `H2SO4`, `Fe^{3+}`, `SO_4^{2-}`, `Ca(OH)_2`, `^{14}_{6}C`)
//! - Reaction equations with forward (`->`), backward (`<-`), equilibrium (`<=>`), resonance (`<->`),
//!   and yields (`=>`) arrows plus optional `[above][below]` reaction conditions
//! - Export to Hancom EqEdit v6.0 ([`chem_to_eqedit`]), LaTeX ([`chem_to_latex`]),
//!   and W3C Presentation MathML 3.0 ([`chem_to_mathml`])
//! - Analytical molecular ring geometry (`Benzene`, `Cyclopropane`, `Cyclobutane`,
//!   `Cyclopentane`, `Cyclohexane`, `Naphthalene`, and custom rings) with substituent vertices
//!   and single/double/triple/aromatic/dashed bonds emitted into [`crate::paint::VectorPath`].

use std::f64::consts::PI;

use crate::paint::{PaintOp, VectorPath};
use crate::renderer::equation::bridge::ast_to_eqedit;
use crate::renderer::equation::{BenzeneStyle, ChemRingStyle, EqNode};
use crate::units::ColorRef;

// ============================================================================
// Chemical Formula & Reaction AST + Parser
// ============================================================================

/// Kind of reaction arrow in a chemical equation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactionArrowKind {
    Forward,
    Backward,
    Equilibrium,
    Resonance,
    Yields,
}

/// Chemical operator or bond separator between species/atoms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChemOp {
    Plus,
    HydrateDot,
    SingleBond,
    DoubleBond,
    TripleBond,
}

/// AST node for a parsed chemical formula or reaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChemNode {
    /// Leading stoichiometric coefficient (e.g., `2` in `2 H_2O`).
    Coefficient(String),
    /// Chemical element with optional stoichiometry subscript, ionic charge, and nuclear isotope.
    Element {
        symbol: String,
        count: Option<String>,
        charge: Option<String>,
        isotope_mass: Option<String>,
        isotope_atomic: Option<String>,
    },
    /// Parenthesized or bracketed functional group / complex ion (e.g., `(OH)_2`, `[Fe(CN)_6]^{4-}`).
    Group {
        open: char,
        close: char,
        items: Vec<ChemNode>,
        count: Option<String>,
        charge: Option<String>,
    },
    /// Physical phase annotation: `(s)`, `(l)`, `(g)`, `(aq)`.
    State(String),
    /// Chemical operator (`+`, hydrate dot, or inline bond).
    Operator(ChemOp),
    /// Reaction arrow with optional reaction conditions above and below.
    ReactionArrow {
        kind: ReactionArrowKind,
        above: Option<String>,
        below: Option<String>,
    },
    /// Fallback literal text.
    Text(String),
}

/// Parsed chemical formula or reaction equation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChemExpression {
    pub nodes: Vec<ChemNode>,
}

/// Parse a chemical formula or reaction string (e.g. `"H_2SO_4"`, `"Fe^{3+}"`,
/// `"2 H_2 + O_2 -> 2 H_2O"`, `"N_2 + 3 H_2 <=>[Fe][450 C] 2 NH_3"`) into a [`ChemExpression`].
pub fn parse_chem_expression(input: &str) -> ChemExpression {
    let chars: Vec<char> = input.chars().collect();
    let mut pos = 0usize;
    let nodes = parse_chem_seq(&chars, &mut pos, None);
    ChemExpression { nodes }
}

fn parse_chem_seq(chars: &[char], pos: &mut usize, stop_char: Option<char>) -> Vec<ChemNode> {
    let mut nodes = Vec::new();
    let mut expect_coefficient = true;

    while *pos < chars.len() {
        let c = chars[*pos];
        if Some(c) == stop_char {
            *pos += 1;
            break;
        }
        if c.is_whitespace() {
            *pos += 1;
            continue;
        }

        // Reaction arrows: `<=>`, `<->`, `->`, `<-`, `=>`, Unicode `⇌`, `→`, `←`, `↔`
        if let Some(kind) = try_consume_arrow(chars, pos) {
            let above = try_consume_bracket_label(chars, pos);
            let below = try_consume_bracket_label(chars, pos);
            nodes.push(ChemNode::ReactionArrow { kind, above, below });
            expect_coefficient = true;
            continue;
        }

        // `+` operator (between species, not inside a charge)
        if c == '+' {
            *pos += 1;
            nodes.push(ChemNode::Operator(ChemOp::Plus));
            expect_coefficient = true;
            continue;
        }

        // Hydrate dot (`*` or `·` or `.` when not part of a decimal)
        if matches!(c, '*' | '·' | '•') {
            *pos += 1;
            nodes.push(ChemNode::Operator(ChemOp::HydrateDot));
            expect_coefficient = true;
            continue;
        }

        // Inline covalent bonds (`-`, `=`, `#`, `≡`)
        if c == '=' {
            *pos += 1;
            nodes.push(ChemNode::Operator(ChemOp::DoubleBond));
            expect_coefficient = false;
            continue;
        }
        if c == '#' || c == '≡' {
            *pos += 1;
            nodes.push(ChemNode::Operator(ChemOp::TripleBond));
            expect_coefficient = false;
            continue;
        }
        if c == '-' && !expect_coefficient {
            *pos += 1;
            nodes.push(ChemNode::Operator(ChemOp::SingleBond));
            continue;
        }

        // Leading stoichiometric coefficient (e.g., `2 H_2O`, `3/2 O_2`)
        if expect_coefficient && c.is_ascii_digit() {
            let start = *pos;
            while *pos < chars.len()
                && (chars[*pos].is_ascii_digit() || chars[*pos] == '.' || chars[*pos] == '/')
            {
                *pos += 1;
            }
            let num: String = chars[start..*pos].iter().collect();
            nodes.push(ChemNode::Coefficient(num));
            expect_coefficient = false;
            continue;
        }

        // Isotope prescript before element: `^{14}_{6}C` or `{}^{14}_{6}C`
        if c == '^' || c == '_' || (c == '{' && chars.get(*pos + 1) == Some(&'}')) {
            let save = *pos;
            if c == '{' && chars.get(*pos + 1) == Some(&'}') {
                *pos += 2;
            }
            let (iso_mass, iso_atomic) = parse_isotope_prescripts(chars, pos);
            if (iso_mass.is_some() || iso_atomic.is_some())
                && *pos < chars.len()
                && chars[*pos].is_ascii_uppercase()
            {
                let symbol = consume_element_symbol(chars, pos);
                let (count, charge) = parse_chem_scripts(chars, pos);
                nodes.push(ChemNode::Element {
                    symbol,
                    count,
                    charge,
                    isotope_mass: iso_mass,
                    isotope_atomic: iso_atomic,
                });
                expect_coefficient = false;
                continue;
            }
            *pos = save;
        }

        // Physical state annotation `(s)`, `(l)`, `(g)`, `(aq)`
        if c == '('
            && let Some(state) = try_consume_state(chars, pos)
        {
            nodes.push(ChemNode::State(state));
            expect_coefficient = false;
            continue;
        }

        // Parenthesized / bracketed group: `(OH)_2`, `[Fe(CN)_6]^{4-}`
        if c == '(' || c == '[' {
            let close = if c == '(' { ')' } else { ']' };
            *pos += 1;
            let items = parse_chem_seq(chars, pos, Some(close));
            let (count, charge) = parse_chem_scripts(chars, pos);
            nodes.push(ChemNode::Group {
                open: c,
                close,
                items,
                count,
                charge,
            });
            expect_coefficient = false;
            continue;
        }

        // Element symbol (`H`, `He`, `Fe`, `Na`, `Cl`, ...)
        if c.is_ascii_uppercase() {
            let symbol = consume_element_symbol(chars, pos);
            let (count, charge) = parse_chem_scripts(chars, pos);
            nodes.push(ChemNode::Element {
                symbol,
                count,
                charge,
                isotope_mass: None,
                isotope_atomic: None,
            });
            expect_coefficient = false;
            continue;
        }

        // Fallback single character / token
        let start = *pos;
        *pos += 1;
        while *pos < chars.len()
            && !chars[*pos].is_whitespace()
            && !matches!(
                chars[*pos],
                '(' | ')' | '[' | ']' | '+' | '-' | '=' | '<' | '>' | '^' | '_' | '*' | '#'
            )
            && !chars[*pos].is_ascii_uppercase()
        {
            *pos += 1;
        }
        let lit: String = chars[start..*pos].iter().collect();
        nodes.push(ChemNode::Text(lit));
        expect_coefficient = false;
    }

    nodes
}

fn try_consume_arrow(chars: &[char], pos: &mut usize) -> Option<ReactionArrowKind> {
    let rem = chars.len() - *pos;
    if rem >= 3 {
        let s: String = chars[*pos..*pos + 3].iter().collect();
        match s.as_str() {
            "<=>" => {
                *pos += 3;
                return Some(ReactionArrowKind::Equilibrium);
            }
            "<->" => {
                *pos += 3;
                return Some(ReactionArrowKind::Resonance);
            }
            _ => {}
        }
    }
    if rem >= 2 {
        let s: String = chars[*pos..*pos + 2].iter().collect();
        match s.as_str() {
            "->" => {
                *pos += 2;
                return Some(ReactionArrowKind::Forward);
            }
            "<-" => {
                *pos += 2;
                return Some(ReactionArrowKind::Backward);
            }
            "=>" => {
                *pos += 2;
                return Some(ReactionArrowKind::Yields);
            }
            _ => {}
        }
    }
    match chars[*pos] {
        '→' => {
            *pos += 1;
            Some(ReactionArrowKind::Forward)
        }
        '←' => {
            *pos += 1;
            Some(ReactionArrowKind::Backward)
        }
        '⇌' | '⇋' | '⇔' => {
            *pos += 1;
            Some(ReactionArrowKind::Equilibrium)
        }
        '↔' => {
            *pos += 1;
            Some(ReactionArrowKind::Resonance)
        }
        '⇒' => {
            *pos += 1;
            Some(ReactionArrowKind::Yields)
        }
        _ => None,
    }
}

fn try_consume_bracket_label(chars: &[char], pos: &mut usize) -> Option<String> {
    if chars.get(*pos) != Some(&'[') {
        return None;
    }
    *pos += 1;
    let mut out = String::new();
    let mut depth = 1usize;
    while *pos < chars.len() && depth > 0 {
        let c = chars[*pos];
        *pos += 1;
        if c == '[' {
            depth += 1;
            out.push(c);
        } else if c == ']' {
            depth -= 1;
            if depth > 0 {
                out.push(c);
            }
        } else {
            out.push(c);
        }
    }
    Some(out.trim().to_string())
}

fn try_consume_state(chars: &[char], pos: &mut usize) -> Option<String> {
    if chars.get(*pos) != Some(&'(') {
        return None;
    }
    let rest: String = chars[*pos + 1..].iter().take(4).collect();
    for state in ["aq", "s", "l", "g"] {
        let pat = format!("{state})");
        if rest.starts_with(&pat) {
            *pos += 1 + pat.len();
            return Some(state.to_string());
        }
    }
    None
}

fn consume_element_symbol(chars: &[char], pos: &mut usize) -> String {
    let mut sym = String::new();
    if *pos < chars.len() && chars[*pos].is_ascii_uppercase() {
        sym.push(chars[*pos]);
        *pos += 1;
        if *pos < chars.len() && chars[*pos].is_ascii_lowercase() {
            sym.push(chars[*pos]);
            *pos += 1;
            // Handle 3-letter IUPAC temporary element names like Uuo if present
            if *pos < chars.len() && chars[*pos].is_ascii_lowercase() && sym.starts_with('U') {
                sym.push(chars[*pos]);
                *pos += 1;
            }
        }
    }
    sym
}

fn consume_script_value(chars: &[char], pos: &mut usize, is_charge: bool) -> String {
    if chars.get(*pos) == Some(&'{') {
        *pos += 1;
        let mut out = String::new();
        let mut depth = 1usize;
        while *pos < chars.len() && depth > 0 {
            let c = chars[*pos];
            *pos += 1;
            if c == '{' {
                depth += 1;
                out.push(c);
            } else if c == '}' {
                depth -= 1;
                if depth > 0 {
                    out.push(c);
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    let start = *pos;
    if is_charge {
        while *pos < chars.len() && chars[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos < chars.len() && matches!(chars[*pos], '+' | '-') {
            *pos += 1;
        }
        if *pos == start && *pos < chars.len() {
            *pos += 1;
        }
    } else {
        while *pos < chars.len() && chars[*pos].is_ascii_digit() {
            *pos += 1;
        }
        if *pos == start && *pos < chars.len() {
            *pos += 1;
        }
    }
    chars[start..*pos].iter().collect()
}

fn parse_isotope_prescripts(chars: &[char], pos: &mut usize) -> (Option<String>, Option<String>) {
    let mut mass = None;
    let mut atomic = None;
    while *pos < chars.len() {
        if chars[*pos] == '^' {
            *pos += 1;
            mass = Some(consume_script_value(chars, pos, false));
        } else if chars[*pos] == '_' {
            *pos += 1;
            atomic = Some(consume_script_value(chars, pos, false));
        } else {
            break;
        }
    }
    (mass, atomic)
}

fn parse_chem_scripts(chars: &[char], pos: &mut usize) -> (Option<String>, Option<String>) {
    let mut count = None;
    let mut charge = None;

    // Implicit digits directly after element or group (e.g., `H2O`, `SO4^2-`)
    if *pos < chars.len() && chars[*pos].is_ascii_digit() {
        let start = *pos;
        while *pos < chars.len() && chars[*pos].is_ascii_digit() {
            *pos += 1;
        }
        count = Some(chars[start..*pos].iter().collect());
    }

    while *pos < chars.len() {
        if chars[*pos] == '_' {
            *pos += 1;
            count = Some(consume_script_value(chars, pos, false));
        } else if chars[*pos] == '^' {
            *pos += 1;
            charge = Some(consume_script_value(chars, pos, true));
        } else {
            break;
        }
    }

    (count, charge)
}

// ============================================================================
// Chemical Formatters (EqEdit v6.0, LaTeX, W3C MathML 3.0)
// ============================================================================

/// Format a chemical formula or reaction into upright-Roman Hancom EqEdit v6.0 script.
pub fn chem_to_eqedit(expr: &str) -> String {
    let parsed = parse_chem_expression(expr);
    format_chem_nodes_eqedit(&parsed.nodes)
}

fn format_chem_nodes_eqedit(nodes: &[ChemNode]) -> String {
    let mut parts = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            ChemNode::Coefficient(n) => parts.push(n.clone()),
            ChemNode::Element {
                symbol,
                count,
                charge,
                isotope_mass,
                isotope_atomic,
            } => {
                let mut s = String::new();
                if isotope_atomic.is_some() || isotope_mass.is_some() {
                    if let Some(a) = isotope_atomic {
                        s.push_str(&format!("LSUB {{{a}}} "));
                    }
                    if let Some(m) = isotope_mass {
                        s.push_str(&format!("LSUP {{{m}}} "));
                    }
                }
                s.push_str(&format!("RM {{{symbol}}}"));
                if let Some(c) = count {
                    s.push_str(&format!("_{{{c}}}"));
                }
                if let Some(q) = charge {
                    s.push_str(&format!("^{{{q}}}"));
                }
                parts.push(s);
            }
            ChemNode::Group {
                open,
                close,
                items,
                count,
                charge,
            } => {
                let inner = format_chem_nodes_eqedit(items);
                let mut s = format!("LEFT {open} {inner} RIGHT {close}");
                if let Some(c) = count {
                    s.push_str(&format!("_{{{c}}}"));
                }
                if let Some(q) = charge {
                    s.push_str(&format!("^{{{q}}}"));
                }
                parts.push(s);
            }
            ChemNode::State(st) => parts.push(format!("RM {{({st})}}")),
            ChemNode::Operator(op) => parts.push(
                match op {
                    ChemOp::Plus => "+",
                    ChemOp::HydrateDot => "cdot",
                    ChemOp::SingleBond => "-",
                    ChemOp::DoubleBond => "=",
                    ChemOp::TripleBond => "equiv",
                }
                .to_string(),
            ),
            ChemNode::ReactionArrow { kind, above, below } => {
                if above.is_some() || below.is_some() {
                    let head = match kind {
                        ReactionArrowKind::Forward => "XRIGHTARROW",
                        ReactionArrowKind::Backward => "XLEFTARROW",
                        ReactionArrowKind::Equilibrium => "XARROW <=>",
                        ReactionArrowKind::Resonance => "XLEFTRIGHTARROW",
                        ReactionArrowKind::Yields => "XARROW =>",
                    };
                    let mut arrow = head.to_string();
                    if let Some(b) = below {
                        arrow.push_str(&format!(" [\"{b}\"]"));
                    }
                    if let Some(a) = above {
                        arrow.push_str(&format!(" {{\"{a}\"}}"));
                    } else {
                        arrow.push_str(" {}");
                    }
                    parts.push(arrow);
                } else {
                    parts.push(
                        match kind {
                            ReactionArrowKind::Forward => "->",
                            ReactionArrowKind::Backward => "<-",
                            ReactionArrowKind::Equilibrium => "<=>",
                            ReactionArrowKind::Resonance => "<->",
                            ReactionArrowKind::Yields => "=>",
                        }
                        .to_string(),
                    );
                }
            }
            ChemNode::Text(t) => parts.push(format!("\"{t}\"")),
        }
    }
    parts.join(" ")
}

/// Format a chemical formula or reaction into clean LaTeX math.
pub fn chem_to_latex(expr: &str) -> String {
    let parsed = parse_chem_expression(expr);
    format_chem_nodes_latex(&parsed.nodes)
}

fn format_chem_nodes_latex(nodes: &[ChemNode]) -> String {
    let mut out = String::new();
    for (idx, node) in nodes.iter().enumerate() {
        let part = match node {
            ChemNode::Coefficient(n) => format!("{n}\\,"),
            ChemNode::Element {
                symbol,
                count,
                charge,
                isotope_mass,
                isotope_atomic,
            } => {
                let mut s = String::new();
                if isotope_atomic.is_some() || isotope_mass.is_some() {
                    s.push_str("{}");
                    if let Some(a) = isotope_atomic {
                        s.push_str(&format!("_{{{a}}}"));
                    }
                    if let Some(m) = isotope_mass {
                        s.push_str(&format!("^{{{m}}}"));
                    }
                }
                s.push_str(&format!("\\mathrm{{{symbol}}}"));
                if let Some(c) = count {
                    s.push_str(&format!("_{{{c}}}"));
                }
                if let Some(q) = charge {
                    s.push_str(&format!("^{{{q}}}"));
                }
                s
            }
            ChemNode::Group {
                open,
                close,
                items,
                count,
                charge,
            } => {
                let inner = format_chem_nodes_latex(items);
                let mut s = format!("{open}{inner}{close}");
                if let Some(c) = count {
                    s.push_str(&format!("_{{{c}}}"));
                }
                if let Some(q) = charge {
                    s.push_str(&format!("^{{{q}}}"));
                }
                s
            }
            ChemNode::State(st) => format!("\\mathrm{{({st})}}"),
            ChemNode::Operator(op) => match op {
                ChemOp::Plus => " + ".to_string(),
                ChemOp::HydrateDot => "\\cdot ".to_string(),
                ChemOp::SingleBond => "-".to_string(),
                ChemOp::DoubleBond => "=".to_string(),
                ChemOp::TripleBond => "\\equiv ".to_string(),
            },
            ChemNode::ReactionArrow { kind, above, below } => {
                if above.is_some() || below.is_some() {
                    let cmd = match kind {
                        ReactionArrowKind::Forward => "\\xrightarrow",
                        ReactionArrowKind::Backward => "\\xleftarrow",
                        ReactionArrowKind::Equilibrium => "\\xLeftrightarrow",
                        ReactionArrowKind::Resonance => "\\xleftrightarrow",
                        ReactionArrowKind::Yields => "\\xRightarrow",
                    };
                    let mut s = format!(" {cmd}");
                    if let Some(b) = below {
                        s.push_str(&format!("[\\text{{{b}}}]"));
                    }
                    if let Some(a) = above {
                        s.push_str(&format!("{{\\text{{{a}}}}}"));
                    } else {
                        s.push_str("{}");
                    }
                    s.push(' ');
                    s
                } else {
                    match kind {
                        ReactionArrowKind::Forward => " \\to ".to_string(),
                        ReactionArrowKind::Backward => " \\leftarrow ".to_string(),
                        ReactionArrowKind::Equilibrium => " \\rightleftharpoons ".to_string(),
                        ReactionArrowKind::Resonance => " \\leftrightarrow ".to_string(),
                        ReactionArrowKind::Yields => " \\Rightarrow ".to_string(),
                    }
                }
            }
            ChemNode::Text(t) => format!("\\text{{{t}}}"),
        };
        if idx > 0 && !out.ends_with(' ') && !part.starts_with(' ') {
            // Keep formula atoms flush without extra spaces
        }
        out.push_str(&part);
    }
    out.trim().to_string()
}

/// Format a chemical formula or reaction into W3C Presentation MathML 3.0.
pub fn chem_to_mathml(expr: &str) -> String {
    let parsed = parse_chem_expression(expr);
    let mut out = String::from(
        "<math xmlns=\"http://www.w3.org/1998/Math/MathML\" display=\"inline\"><mrow>",
    );
    emit_chem_mathml(&parsed.nodes, &mut out);
    out.push_str("</mrow></math>");
    out
}

fn emit_chem_mathml(nodes: &[ChemNode], out: &mut String) {
    for node in nodes {
        match node {
            ChemNode::Coefficient(n) => {
                out.push_str("<mn>");
                out.push_str(n);
                out.push_str("</mn><mspace width=\"0.167em\"/>");
            }
            ChemNode::Element {
                symbol,
                count,
                charge,
                isotope_mass,
                isotope_atomic,
            } => {
                let base = format!("<mi mathvariant=\"normal\">{symbol}</mi>");
                if isotope_mass.is_some() || isotope_atomic.is_some() {
                    out.push_str("<mmultiscripts>");
                    out.push_str(&base);
                    if count.is_some() || charge.is_some() {
                        emit_opt_chem_script(count.as_deref(), out);
                        emit_opt_chem_script(charge.as_deref(), out);
                    }
                    out.push_str("<mprescripts/>");
                    emit_opt_chem_script(isotope_atomic.as_deref(), out);
                    emit_opt_chem_script(isotope_mass.as_deref(), out);
                    out.push_str("</mmultiscripts>");
                } else {
                    emit_chem_base_scripts(&base, count.as_deref(), charge.as_deref(), out);
                }
            }
            ChemNode::Group {
                open,
                close,
                items,
                count,
                charge,
            } => {
                let mut grp = format!("<mrow><mo>{open}</mo>");
                emit_chem_mathml(items, &mut grp);
                grp.push_str(&format!("<mo>{close}</mo></mrow>"));
                emit_chem_base_scripts(&grp, count.as_deref(), charge.as_deref(), out);
            }
            ChemNode::State(st) => {
                out.push_str(&format!("<mtext>({st})</mtext>"));
            }
            ChemNode::Operator(op) => {
                let sym = match op {
                    ChemOp::Plus => "+",
                    ChemOp::HydrateDot => "·",
                    ChemOp::SingleBond => "−",
                    ChemOp::DoubleBond => "=",
                    ChemOp::TripleBond => "≡",
                };
                out.push_str(&format!("<mo>{sym}</mo>"));
            }
            ChemNode::ReactionArrow { kind, above, below } => {
                let arrow = match kind {
                    ReactionArrowKind::Forward => "→",
                    ReactionArrowKind::Backward => "←",
                    ReactionArrowKind::Equilibrium => "⇌",
                    ReactionArrowKind::Resonance => "↔",
                    ReactionArrowKind::Yields => "⇒",
                };
                let mo = format!("<mo stretchy=\"true\">{arrow}</mo>");
                match (above, below) {
                    (Some(a), Some(b)) => {
                        out.push_str(&format!(
                            "<munderover>{mo}<mtext>{b}</mtext><mtext>{a}</mtext></munderover>"
                        ));
                    }
                    (Some(a), None) => {
                        out.push_str(&format!("<mover>{mo}<mtext>{a}</mtext></mover>"));
                    }
                    (None, Some(b)) => {
                        out.push_str(&format!("<munder>{mo}<mtext>{b}</mtext></munder>"));
                    }
                    (None, None) => out.push_str(&mo),
                }
            }
            ChemNode::Text(t) => {
                out.push_str("<mtext>");
                out.push_str(t);
                out.push_str("</mtext>");
            }
        }
    }
}

fn emit_opt_chem_script(val: Option<&str>, out: &mut String) {
    match val {
        Some(v) if v.chars().all(|c| c.is_ascii_digit()) => {
            out.push_str("<mn>");
            out.push_str(v);
            out.push_str("</mn>");
        }
        Some(v) => {
            out.push_str("<mtext>");
            out.push_str(v);
            out.push_str("</mtext>");
        }
        None => out.push_str("<none/>"),
    }
}

fn emit_chem_base_scripts(base: &str, sub: Option<&str>, sup: Option<&str>, out: &mut String) {
    match (sub, sup) {
        (Some(s), Some(p)) => {
            out.push_str("<msubsup>");
            out.push_str(base);
            emit_opt_chem_script(Some(s), out);
            emit_opt_chem_script(Some(p), out);
            out.push_str("</msubsup>");
        }
        (Some(s), None) => {
            out.push_str("<msub>");
            out.push_str(base);
            emit_opt_chem_script(Some(s), out);
            out.push_str("</msub>");
        }
        (None, Some(p)) => {
            out.push_str("<msup>");
            out.push_str(base);
            emit_opt_chem_script(Some(p), out);
            out.push_str("</msup>");
        }
        (None, None) => out.push_str(base),
    }
}

// ============================================================================
// Molecular Ring Geometry & VectorPath Builder
// ============================================================================

/// Covalent bond order for ring edges and exocyclic substituent attachments.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BondOrder {
    #[default]
    Single,
    Double,
    Triple,
    Aromatic,
    Dashed,
}

/// Standard molecular ring templates supported by the clean-room chemistry renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingTemplate {
    Cyclopropane,
    Cyclobutane,
    Cyclopentane,
    Cyclohexane,
    Benzene {
        aromatic_circle: bool,
    },
    /// Fused bicyclic 10-vertex aromatic ring (two regular hexagons sharing edge C4a–C8a).
    Naphthalene {
        aromatic_circles: bool,
    },
    /// Arbitrary `3..=8`-sided ring with explicit per-edge bond orders.
    Custom {
        sides: u8,
        bonds: Vec<(usize, usize, BondOrder)>,
    },
}

/// Exocyclic substituent attached to a 1-based ring vertex.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingSubstituent {
    /// 1-based vertex index (`1..=vertex_count`).
    pub vertex: usize,
    pub label: String,
    pub bond: BondOrder,
}

/// Full specification for laying out a molecular ring diagram into [`VectorPath`] geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct MolecularRingSpec {
    pub template: RingTemplate,
    pub center_x: f64,
    pub center_y: f64,
    pub bond_length_px: f64,
    pub rotation_deg: f64,
    pub substituents: Vec<RingSubstituent>,
    /// Optional ring heteroatoms (1-based vertex index -> element symbol, e.g., `(1, "N")` for pyridine).
    pub heteroatoms: Vec<(usize, String)>,
}

impl MolecularRingSpec {
    pub fn benzene(cx: f64, cy: f64, bond_length_px: f64, aromatic_circle: bool) -> Self {
        Self {
            template: RingTemplate::Benzene { aromatic_circle },
            center_x: cx,
            center_y: cy,
            bond_length_px,
            rotation_deg: 0.0,
            substituents: Vec::new(),
            heteroatoms: Vec::new(),
        }
    }

    pub fn naphthalene(cx: f64, cy: f64, bond_length_px: f64, aromatic_circles: bool) -> Self {
        Self {
            template: RingTemplate::Naphthalene { aromatic_circles },
            center_x: cx,
            center_y: cy,
            bond_length_px,
            rotation_deg: 0.0,
            substituents: Vec::new(),
            heteroatoms: Vec::new(),
        }
    }

    pub fn with_substituent(
        mut self,
        vertex: usize,
        label: impl Into<String>,
        bond: BondOrder,
    ) -> Self {
        self.substituents.push(RingSubstituent {
            vertex,
            label: label.into(),
            bond,
        });
        self
    }

    pub fn with_heteroatom(mut self, vertex: usize, symbol: impl Into<String>) -> Self {
        self.heteroatoms.push((vertex, symbol.into()));
        self
    }
}

/// Positioned text label (substituent or heteroatom) on a molecular ring layout.
#[derive(Debug, Clone, PartialEq)]
pub struct ChemLabelPos {
    pub x: f64,
    pub y: f64,
    pub text: String,
    pub vertex_index: usize,
    pub is_heteroatom: bool,
}

/// Complete vector geometry output for a molecular ring diagram.
#[derive(Debug, Clone, PartialEq)]
pub struct MolecularRingLayout {
    /// Individual [`VectorPath`] objects for each bond / aromatic ring circle.
    pub bond_paths: Vec<VectorPath>,
    /// All bond paths merged into a single deterministic [`VectorPath`].
    pub combined_path: VectorPath,
    /// Exact `(x, y)` coordinates of all ring vertices (0-indexed; vertex `k` = index `k - 1`).
    pub vertices: Vec<(f64, f64)>,
    /// Positioned substituent and heteroatom labels.
    pub labels: Vec<ChemLabelPos>,
    /// Axis-aligned bounding box `(min_x, min_y, max_x, max_y)`.
    pub bounds: (f64, f64, f64, f64),
}

/// Compute exact analytical molecular ring bond paths ([`VectorPath`]) and label positions.
pub fn layout_molecular_ring(spec: &MolecularRingSpec) -> MolecularRingLayout {
    let bond_len = spec.bond_length_px.max(4.0);
    let rot_rad = spec.rotation_deg.to_radians();
    let double_offset = (bond_len * 0.16).max(1.8);
    let triple_offset = (bond_len * 0.14).max(1.5);

    let (raw_vertices, raw_edges, ring_centers, draw_circles) =
        build_ring_topology(&spec.template, bond_len);

    // Apply rotation around origin and translate to (center_x, center_y).
    let rotate_pt = |(x, y): (f64, f64)| -> (f64, f64) {
        let cos_r = rot_rad.cos();
        let sin_r = rot_rad.sin();
        (
            spec.center_x + x * cos_r - y * sin_r,
            spec.center_y + x * sin_r + y * cos_r,
        )
    };

    let vertices: Vec<(f64, f64)> = raw_vertices.into_iter().map(rotate_pt).collect();
    let centers: Vec<(f64, f64)> = ring_centers.into_iter().map(rotate_pt).collect();

    let mut bond_paths: Vec<VectorPath> = Vec::new();
    let mut combined = VectorPath::new();

    for (u, v, order, center_idx) in raw_edges {
        if u >= vertices.len() || v >= vertices.len() {
            continue;
        }
        let p1 = vertices[u];
        let p2 = vertices[v];
        let ring_center = centers
            .get(center_idx)
            .copied()
            .unwrap_or((spec.center_x, spec.center_y));
        let path = build_bond_vector_path(
            p1,
            p2,
            order,
            Some(ring_center),
            double_offset,
            triple_offset,
        );
        combined.verbs.extend_from_slice(&path.verbs);
        bond_paths.push(path);
    }

    // Inscribed aromatic circles (for Benzene{aromatic_circle: true} / Naphthalene{aromatic_circles: true})
    if draw_circles {
        let circle_r = bond_len * 0.56;
        for &(cx, cy) in &centers {
            let circle = VectorPath::from_ellipse(cx, cy, circle_r, circle_r);
            combined.verbs.extend_from_slice(&circle.verbs);
            bond_paths.push(circle);
        }
    }

    let mut labels = Vec::new();

    // Heteroatoms at ring vertices
    for (v_idx, sym) in &spec.heteroatoms {
        if *v_idx >= 1 && *v_idx <= vertices.len() {
            let (vx, vy) = vertices[*v_idx - 1];
            labels.push(ChemLabelPos {
                x: vx,
                y: vy,
                text: sym.clone(),
                vertex_index: *v_idx,
                is_heteroatom: true,
            });
        }
    }

    // Exocyclic substituent bonds & labels
    let sub_len = bond_len * 0.72;
    for sub in &spec.substituents {
        if sub.vertex < 1 || sub.vertex > vertices.len() {
            continue;
        }
        let v_pos = vertices[sub.vertex - 1];
        // Choose nearest ring center to project outward radially.
        let ref_center = nearest_center(v_pos, &centers).unwrap_or((spec.center_x, spec.center_y));
        let dx = v_pos.0 - ref_center.0;
        let dy = v_pos.1 - ref_center.1;
        let norm = (dx * dx + dy * dy).sqrt().max(1e-6);
        let ux = dx / norm;
        let uy = dy / norm;

        let bond_end = (v_pos.0 + ux * sub_len, v_pos.1 + uy * sub_len);
        let path = build_bond_vector_path(
            v_pos,
            bond_end,
            sub.bond,
            None,
            double_offset,
            triple_offset,
        );
        combined.verbs.extend_from_slice(&path.verbs);
        bond_paths.push(path);

        let label_pt = (
            v_pos.0 + ux * (sub_len + bond_len * 0.28),
            v_pos.1 + uy * (sub_len + bond_len * 0.28),
        );
        labels.push(ChemLabelPos {
            x: label_pt.0,
            y: label_pt.1,
            text: sub.label.clone(),
            vertex_index: sub.vertex,
            is_heteroatom: false,
        });
    }

    // Compute exact bounding box over vertices and labels
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for &(x, y) in &vertices {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    for lbl in &labels {
        min_x = min_x.min(lbl.x);
        min_y = min_y.min(lbl.y);
        max_x = max_x.max(lbl.x);
        max_y = max_y.max(lbl.y);
    }
    if !min_x.is_finite() {
        min_x = spec.center_x;
        min_y = spec.center_y;
        max_x = spec.center_x;
        max_y = spec.center_y;
    }

    MolecularRingLayout {
        bond_paths,
        combined_path: combined,
        vertices,
        labels,
        bounds: (min_x, min_y, max_x, max_y),
    }
}

/// Bridge an [`EqNode::Benzene`] or [`EqNode::ChemRing`] directly into a [`MolecularRingLayout`].
pub fn layout_eq_node_ring(
    node: &EqNode,
    center_x: f64,
    center_y: f64,
    bond_length_px: f64,
) -> Option<MolecularRingLayout> {
    match node {
        EqNode::Benzene {
            style,
            substituents,
        } => {
            let mut spec = MolecularRingSpec::benzene(
                center_x,
                center_y,
                bond_length_px,
                *style == BenzeneStyle::Circle,
            );
            for (idx, sub) in substituents {
                spec.substituents.push(RingSubstituent {
                    vertex: usize::from(*idx),
                    label: ast_to_eqedit(sub),
                    bond: BondOrder::Single,
                });
            }
            Some(layout_molecular_ring(&spec))
        }
        EqNode::ChemRing {
            sides,
            style,
            substituents,
        } => {
            let n = (*sides).clamp(3, 8);
            let template = match (n, style) {
                (3, ChemRingStyle::Plain) => RingTemplate::Cyclopropane,
                (4, ChemRingStyle::Plain) => RingTemplate::Cyclobutane,
                (5, ChemRingStyle::Plain) => RingTemplate::Cyclopentane,
                (6, ChemRingStyle::Plain) => RingTemplate::Cyclohexane,
                (6, ChemRingStyle::AlternatingBonds) => RingTemplate::Benzene {
                    aromatic_circle: false,
                },
                (6, ChemRingStyle::Circle) => RingTemplate::Benzene {
                    aromatic_circle: true,
                },
                _ => {
                    let bonds = (0..usize::from(n))
                        .map(|i| {
                            let next = (i + 1) % usize::from(n);
                            let ord = if *style == ChemRingStyle::AlternatingBonds && i % 2 == 0 {
                                BondOrder::Double
                            } else {
                                BondOrder::Single
                            };
                            (i, next, ord)
                        })
                        .collect();
                    RingTemplate::Custom { sides: n, bonds }
                }
            };
            let mut spec = MolecularRingSpec {
                template,
                center_x,
                center_y,
                bond_length_px,
                rotation_deg: 0.0,
                substituents: Vec::new(),
                heteroatoms: Vec::new(),
            };
            for (idx, sub) in substituents {
                spec.substituents.push(RingSubstituent {
                    vertex: usize::from(*idx),
                    label: ast_to_eqedit(sub),
                    bond: BondOrder::Single,
                });
            }
            Some(layout_molecular_ring(&spec))
        }
        _ => None,
    }
}

/// Convert a [`MolecularRingLayout`] into Paint IR v1 [`PaintOp`] stroke and text operations.
pub fn ring_to_paint_ops(
    layout: &MolecularRingLayout,
    stroke_width: f64,
    font_size_px: f64,
    color: ColorRef,
) -> Vec<PaintOp> {
    let mut ops = Vec::with_capacity(1 + layout.labels.len());
    if !layout.combined_path.is_empty() {
        ops.push(PaintOp::StrokePath {
            cmds: layout.combined_path.to_path_cmds(),
            width: stroke_width.max(0.5),
            color,
        });
    }
    for lbl in &layout.labels {
        let est_width = lbl.text.chars().count() as f64 * font_size_px * 0.58;
        ops.push(PaintOp::TextRun {
            x: lbl.x - est_width * 0.5,
            y: lbl.y + font_size_px * 0.35,
            text: lbl.text.clone(),
            font_family: "serif".to_string(),
            font_size_px,
            bold: false,
            italic: false,
            underline: false,
            strikeout: false,
            color,
            width_px: est_width,
        });
    }
    ops
}

type RingTopology = (
    Vec<(f64, f64)>,
    Vec<(usize, usize, BondOrder, usize)>,
    Vec<(f64, f64)>,
    bool,
);

fn build_ring_topology(template: &RingTemplate, bond_len: f64) -> RingTopology {
    match template {
        RingTemplate::Cyclopropane => regular_polygon_topology(3, bond_len, false, false),
        RingTemplate::Cyclobutane => regular_polygon_topology(4, bond_len, false, false),
        RingTemplate::Cyclopentane => regular_polygon_topology(5, bond_len, false, false),
        RingTemplate::Cyclohexane => regular_polygon_topology(6, bond_len, false, false),
        RingTemplate::Benzene { aromatic_circle } => {
            regular_polygon_topology(6, bond_len, !*aromatic_circle, *aromatic_circle)
        }
        RingTemplate::Naphthalene { aromatic_circles } => {
            naphthalene_topology(bond_len, *aromatic_circles)
        }
        RingTemplate::Custom { sides, bonds } => {
            let n = usize::from((*sides).clamp(3, 8));
            let radius = bond_len / (2.0 * (PI / n as f64).sin());
            let verts = regular_polygon_vertices(n, radius);
            let edges = if bonds.is_empty() {
                (0..n)
                    .map(|i| (i, (i + 1) % n, BondOrder::Single, 0))
                    .collect()
            } else {
                bonds
                    .iter()
                    .map(|&(u, v, ord)| (u % n, v % n, ord, 0))
                    .collect()
            };
            (verts, edges, vec![(0.0, 0.0)], false)
        }
    }
}

fn regular_polygon_vertices(sides: usize, radius: f64) -> Vec<(f64, f64)> {
    let mut verts = Vec::with_capacity(sides);
    for i in 0..sides {
        // Vertex 1 (index 0) at top (-90 deg), proceeding clockwise.
        let angle = -PI * 0.5 + 2.0 * PI * (i as f64) / (sides as f64);
        verts.push((radius * angle.cos(), radius * angle.sin()));
    }
    verts
}

fn regular_polygon_topology(
    sides: usize,
    bond_len: f64,
    alternating_double: bool,
    circle: bool,
) -> RingTopology {
    let radius = bond_len / (2.0 * (PI / sides as f64).sin());
    let verts = regular_polygon_vertices(sides, radius);
    let edges = (0..sides)
        .map(|i| {
            let next = (i + 1) % sides;
            let ord = if alternating_double && i % 2 == 0 {
                BondOrder::Double
            } else {
                BondOrder::Single
            };
            (i, next, ord, 0)
        })
        .collect();
    (verts, edges, vec![(0.0, 0.0)], circle)
}

fn naphthalene_topology(bond_len: f64, aromatic_circles: bool) -> RingTopology {
    // Two regular hexagons sharing the central vertical edge (indices 8 and 9).
    let apothem = bond_len * (3.0_f64).sqrt() * 0.5;
    let half_l = bond_len * 0.5;

    // IUPAC order (1..=10 -> 0..=9):
    // 0 (C1): right top
    // 1 (C2): right top-right
    // 2 (C3): right bottom-right
    // 3 (C4): right bottom
    // 4 (C5): left bottom
    // 5 (C6): left bottom-left
    // 6 (C7): left top-left
    // 7 (C8): left top
    // 8 (C4a): shared bottom
    // 9 (C8a): shared top
    let verts = vec![
        (apothem, -bond_len),      // 0: C1
        (2.0 * apothem, -half_l),  // 1: C2
        (2.0 * apothem, half_l),   // 2: C3
        (apothem, bond_len),       // 3: C4
        (-apothem, bond_len),      // 4: C5
        (-2.0 * apothem, half_l),  // 5: C6
        (-2.0 * apothem, -half_l), // 6: C7
        (-apothem, -bond_len),     // 7: C8
        (0.0, half_l),             // 8: C4a (shared bottom)
        (0.0, -half_l),            // 9: C8a (shared top)
    ];

    let centers = vec![
        (apothem, 0.0),  // 0: right ring center
        (-apothem, 0.0), // 1: left ring center
    ];

    let dbl = if aromatic_circles {
        BondOrder::Single
    } else {
        BondOrder::Double
    };

    // 11 bonds forming the fused bicyclic Kekulé structure (5 double bonds + 6 single bonds)
    let edges = vec![
        // Right ring outer bonds (center 0)
        (9, 0, BondOrder::Single, 0),
        (0, 1, dbl, 0),
        (1, 2, BondOrder::Single, 0),
        (2, 3, dbl, 0),
        (3, 8, BondOrder::Single, 0),
        // Shared central bridge C4a–C8a (double in canonical Kekulé structure)
        (8, 9, dbl, 0),
        // Left ring outer bonds (center 1)
        (8, 4, BondOrder::Single, 1),
        (4, 5, dbl, 1),
        (5, 6, BondOrder::Single, 1),
        (6, 7, dbl, 1),
        (7, 9, BondOrder::Single, 1),
    ];

    (verts, edges, centers, aromatic_circles)
}

fn nearest_center(pt: (f64, f64), centers: &[(f64, f64)]) -> Option<(f64, f64)> {
    centers.iter().copied().min_by(|a, b| {
        let da = (pt.0 - a.0).powi(2) + (pt.1 - a.1).powi(2);
        let db = (pt.0 - b.0).powi(2) + (pt.1 - b.1).powi(2);
        da.total_cmp(&db)
    })
}

fn build_bond_vector_path(
    p1: (f64, f64),
    p2: (f64, f64),
    order: BondOrder,
    inward_target: Option<(f64, f64)>,
    double_offset: f64,
    triple_offset: f64,
) -> VectorPath {
    let mut path = VectorPath::new();
    let dx = p2.0 - p1.0;
    let dy = p2.1 - p1.1;
    let len = (dx * dx + dy * dy).sqrt().max(1e-6);
    let tx = dx / len;
    let ty = dy / len;
    let mut nx = -ty;
    let mut ny = tx;

    // Orient normal inward toward the ring center when drawing endocyclic bonds.
    if let Some((cx, cy)) = inward_target {
        let mid_x = (p1.0 + p2.0) * 0.5;
        let mid_y = (p1.1 + p2.1) * 0.5;
        if nx * (cx - mid_x) + ny * (cy - mid_y) < 0.0 {
            nx = -nx;
            ny = -ny;
        }
    }

    match order {
        BondOrder::Single => {
            path.move_to(p1.0, p1.1).line_to(p2.0, p2.1);
        }
        BondOrder::Double => {
            if inward_target.is_some() {
                // Endocyclic double bond: full outer skeletal edge + inset inner parallel stroke.
                path.move_to(p1.0, p1.1).line_to(p2.0, p2.1);
                let inset = len * 0.14;
                let a = (
                    p1.0 + tx * inset + nx * double_offset,
                    p1.1 + ty * inset + ny * double_offset,
                );
                let b = (
                    p2.0 - tx * inset + nx * double_offset,
                    p2.1 - ty * inset + ny * double_offset,
                );
                path.move_to(a.0, a.1).line_to(b.0, b.1);
            } else {
                // Exocyclic double bond: two symmetric parallel strokes.
                let half = double_offset * 0.5;
                path.move_to(p1.0 + nx * half, p1.1 + ny * half)
                    .line_to(p2.0 + nx * half, p2.1 + ny * half)
                    .move_to(p1.0 - nx * half, p1.1 - ny * half)
                    .line_to(p2.0 - nx * half, p2.1 - ny * half);
            }
        }
        BondOrder::Triple => {
            path.move_to(p1.0, p1.1)
                .line_to(p2.0, p2.1)
                .move_to(p1.0 + nx * triple_offset, p1.1 + ny * triple_offset)
                .line_to(p2.0 + nx * triple_offset, p2.1 + ny * triple_offset)
                .move_to(p1.0 - nx * triple_offset, p1.1 - ny * triple_offset)
                .line_to(p2.0 - nx * triple_offset, p2.1 - ny * triple_offset);
        }
        BondOrder::Aromatic => {
            // Solid outer bond + dashed inner aromatic partial bond.
            path.move_to(p1.0, p1.1).line_to(p2.0, p2.1);
            let inset = len * 0.15;
            let segments = 3usize;
            let usable = (len - 2.0 * inset).max(1.0);
            let step = usable / (segments as f64 * 2.0 - 1.0);
            for i in 0..segments {
                let d0 = inset + (i as f64 * 2.0) * step;
                let d1 = (d0 + step).min(len - inset);
                path.move_to(
                    p1.0 + tx * d0 + nx * double_offset,
                    p1.1 + ty * d0 + ny * double_offset,
                )
                .line_to(
                    p1.0 + tx * d1 + nx * double_offset,
                    p1.1 + ty * d1 + ny * double_offset,
                );
            }
        }
        BondOrder::Dashed => {
            let dashes = 4usize;
            let step = len / (dashes as f64 * 2.0 - 1.0);
            for i in 0..dashes {
                let d0 = (i as f64 * 2.0) * step;
                let d1 = (d0 + step).min(len);
                path.move_to(p1.0 + tx * d0, p1.1 + ty * d0)
                    .line_to(p1.0 + tx * d1, p1.1 + ty * d1);
            }
        }
    }

    path
}
