//! Recursive-descent AST parser for Hancom Equation Script v6.0.
//!
//! Enforces strict command classification precedence (per `RENDERER_AND_PAINT_SPEC.md` §5.1)
//! and a recursion depth guard (`MAX_PARSE_DEPTH = 64`) to prevent stack overflow on
//! pathological or adversarial nested expressions.

use crate::renderer::equation::lexer::tokenize;
use crate::renderer::equation::symbols::{
    is_integral_glyph, is_stacked_limit_glyph, lookup_decoration, lookup_font_style,
    lookup_math_symbol, lookup_negated_symbol, lookup_roman_function, parse_eq_color,
};
use crate::renderer::equation::{
    BenzeneStyle, ChemRingStyle, EqDecoration, EqFontStyle, EqNode, ExtArrowDir, MatrixColAlign,
    MatrixKind, PhantomKind, PileAlign,
};
use crate::units::ColorRef;

/// Maximum nesting depth permitted by the equation AST parser (DoS / stack-overflow guard).
pub const MAX_PARSE_DEPTH: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopCond {
    Eof,
    Brace,
    Right,
}

/// Parse a Hancom Equation Script v6.0 string into an [`EqNode`] AST.
pub fn parse_equation(script: &str) -> EqNode {
    let tokens = tokenize(script);
    let mut pos = 0;
    parse_seq(&tokens, &mut pos, StopCond::Eof, 0)
}

fn strip_bs(tok: &str) -> &str {
    tok.strip_prefix('\\').unwrap_or(tok)
}

fn parse_seq(tokens: &[String], pos: &mut usize, stop: StopCond, depth: usize) -> EqNode {
    if depth >= MAX_PARSE_DEPTH {
        if *pos < tokens.len() {
            *pos += 1;
        }
        return EqNode::Symbol(String::new());
    }
    let mut items: Vec<EqNode> = Vec::new();
    while *pos < tokens.len() {
        let tok = &tokens[*pos];
        let kw = strip_bs(tok);
        match stop {
            StopCond::Brace if tok == "}" => {
                *pos += 1;
                break;
            }
            StopCond::Right if kw.eq_ignore_ascii_case("RIGHT") => {
                *pos += 1;
                break;
            }
            _ => {}
        }

        // Infix structural operators (precedence tier 1)
        if kw.eq_ignore_ascii_case("OVER") {
            *pos += 1;
            let num = items.pop().unwrap_or_else(|| EqNode::Symbol(String::new()));
            let den = parse_primary(tokens, pos, depth + 1);
            items.push(EqNode::Frac(Box::new(num), Box::new(den)));
            continue;
        }
        if kw.eq_ignore_ascii_case("ATOP") {
            *pos += 1;
            let num = items.pop().unwrap_or_else(|| EqNode::Symbol(String::new()));
            let den = parse_primary(tokens, pos, depth + 1);
            items.push(EqNode::Atop(Box::new(num), Box::new(den)));
            continue;
        }
        if kw.eq_ignore_ascii_case("CHOOSE") {
            *pos += 1;
            let num = items.pop().unwrap_or_else(|| EqNode::Symbol(String::new()));
            let den = parse_primary(tokens, pos, depth + 1);
            items.push(EqNode::Binom(Box::new(num), Box::new(den)));
            continue;
        }

        let start_pos = *pos;
        items.push(parse_primary(tokens, pos, depth + 1));
        if *pos == start_pos {
            *pos += 1;
            break;
        }
    }
    collapse_row(items)
}

fn is_stacked_big_op(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => is_stacked_limit_glyph(s),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => is_stacked_big_op(body),
        _ => false,
    }
}

pub(crate) fn is_integral_node(node: &EqNode) -> bool {
    match node {
        EqNode::Symbol(s) => is_integral_glyph(s),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => is_integral_node(body),
        _ => false,
    }
}

fn parse_primary(tokens: &[String], pos: &mut usize, depth: usize) -> EqNode {
    parse_primary_inner(tokens, pos, true, depth)
}

fn parse_raw_group_string(tokens: &[String], pos: &mut usize) -> String {
    if *pos >= tokens.len() {
        return String::new();
    }
    if tokens[*pos] == "{" {
        *pos += 1;
        let mut out = Vec::new();
        let mut brace_depth = 1usize;
        while *pos < tokens.len() && brace_depth > 0 {
            let t = &tokens[*pos];
            *pos += 1;
            if t == "{" {
                brace_depth += 1;
                out.push(t.clone());
            } else if t == "}" {
                brace_depth -= 1;
                if brace_depth > 0 {
                    out.push(t.clone());
                }
            } else {
                out.push(t.clone());
            }
        }
        out.join(" ")
    } else {
        let s = tokens[*pos].clone();
        *pos += 1;
        s
    }
}

fn normalize_delim_token(raw: &str) -> String {
    match raw {
        "\\{" => "{".to_string(),
        "\\}" => "}".to_string(),
        "\\|" => "||".to_string(),
        "\\langle" => "langle".to_string(),
        "\\rangle" => "rangle".to_string(),
        "\\lfloor" => "lfloor".to_string(),
        "\\rfloor" => "rfloor".to_string(),
        "\\lceil" => "lceil".to_string(),
        "\\rceil" => "rceil".to_string(),
        "\\vert" => "|".to_string(),
        "\\Vert" | "\\dvert" => "||".to_string(),
        other => strip_bs(other).to_string(),
    }
}

fn parse_spacing_token(tok: &str) -> Option<f64> {
    match tok {
        "~" | "\\ " => return Some(0.25),
        "`" | "\\," => return Some(0.167),
        "\\;" => return Some(0.278),
        "\\:" => return Some(0.222),
        "\\!" => return Some(-0.167),
        _ => {}
    }
    match strip_bs(tok).to_ascii_uppercase().as_str() {
        "SPACE" | "MEDSPACE" => Some(0.25),
        "THINSPACE" => Some(0.167),
        "THICKSPACE" => Some(0.278),
        "NEGSPACE" => Some(-0.167),
        "ENSPACE" => Some(0.5),
        "QUAD" => Some(1.0),
        "QQUAD" => Some(2.0),
        _ => None,
    }
}

fn parse_primary_inner(
    tokens: &[String],
    pos: &mut usize,
    allow_outer_scripts: bool,
    depth: usize,
) -> EqNode {
    if *pos >= tokens.len() {
        return EqNode::Symbol(String::new());
    }
    if depth >= MAX_PARSE_DEPTH {
        *pos += 1;
        return EqNode::Symbol(String::new());
    }
    let tok = tokens[*pos].clone();
    let kw = strip_bs(&tok);
    let upper = kw.to_ascii_uppercase();

    // Quoted literal string `"..."`
    if let Some(rest) = tok.strip_prefix('"') {
        *pos += 1;
        let inner = rest.strip_suffix('"').unwrap_or(rest);
        let unescaped = inner.replace("\\\"", "\"");
        return EqNode::Text(unescaped);
    }

    // Explicit spacing commands
    if let Some(em) = parse_spacing_token(&tok) {
        *pos += 1;
        return EqNode::Space { em };
    }

    // Standalone escaped braces `\{` / `\}`
    if tok == "\\{" {
        *pos += 1;
        return EqNode::Symbol("{".to_string());
    }
    if tok == "\\}" {
        *pos += 1;
        return EqNode::Symbol("}".to_string());
    }
    if tok == "\\|" {
        *pos += 1;
        return EqNode::Symbol("‖".to_string());
    }

    let mut base = if tok == "{" {
        *pos += 1;
        parse_seq(tokens, pos, StopCond::Brace, depth + 1)
    } else if upper == "LEFT" {
        *pos += 1;
        let left_delim = if *pos < tokens.len() {
            let d = normalize_delim_token(&tokens[*pos]);
            *pos += 1;
            d
        } else {
            "(".to_string()
        };
        let body = parse_seq(tokens, pos, StopCond::Right, depth + 1);
        let right_delim = if *pos < tokens.len() {
            let d = normalize_delim_token(&tokens[*pos]);
            *pos += 1;
            d
        } else {
            ".".to_string()
        };
        EqNode::Delimited {
            left: left_delim,
            right: right_delim,
            body: Box::new(body),
        }
    } else if matches!(upper.as_str(), "FRAC" | "DFRAC" | "TFRAC") {
        *pos += 1;
        let num = parse_primary(tokens, pos, depth + 1);
        let den = parse_primary(tokens, pos, depth + 1);
        let frac = EqNode::Frac(Box::new(num), Box::new(den));
        if upper == "TFRAC" {
            EqNode::Scaled {
                scale: 0.82,
                body: Box::new(frac),
            }
        } else {
            frac
        }
    } else if upper == "BINOM" {
        *pos += 1;
        let top = parse_primary(tokens, pos, depth + 1);
        let bot = parse_primary(tokens, pos, depth + 1);
        EqNode::Binom(Box::new(top), Box::new(bot))
    } else if matches!(upper.as_str(), "TEXT" | "OPERATORNAME") {
        *pos += 1;
        let raw = parse_raw_group_string(tokens, pos);
        EqNode::Text(raw)
    } else if matches!(upper.as_str(), "PHANTOM" | "HPHANTOM" | "VPHANTOM") {
        let kind = match upper.as_str() {
            "HPHANTOM" => PhantomKind::Horizontal,
            "VPHANTOM" => PhantomKind::Vertical,
            _ => PhantomKind::Full,
        };
        *pos += 1;
        let body = parse_primary(tokens, pos, depth + 1);
        EqNode::Phantom {
            kind,
            body: Box::new(body),
        }
    } else if matches!(upper.as_str(), "OVERSET" | "STACKREL") {
        *pos += 1;
        let top = parse_primary(tokens, pos, depth + 1);
        let op = parse_primary(tokens, pos, depth + 1);
        EqNode::Rel {
            op: Box::new(op),
            over: Some(Box::new(top)),
            under: None,
        }
    } else if upper == "UNDERSET" {
        *pos += 1;
        let bot = parse_primary(tokens, pos, depth + 1);
        let op = parse_primary(tokens, pos, depth + 1);
        EqNode::Rel {
            op: Box::new(op),
            over: None,
            under: Some(Box::new(bot)),
        }
    } else if upper == "REL" {
        *pos += 1;
        let op = parse_primary(tokens, pos, depth + 1);
        let over = if *pos < tokens.len()
            && tokens[*pos] != "}"
            && !strip_bs(&tokens[*pos]).eq_ignore_ascii_case("RIGHT")
        {
            Some(Box::new(parse_primary(tokens, pos, depth + 1)))
        } else {
            None
        };
        let under = if tokens.get(*pos).map(String::as_str) == Some("{") {
            Some(Box::new(parse_primary(tokens, pos, depth + 1)))
        } else {
            None
        };
        EqNode::Rel {
            op: Box::new(op),
            over,
            under,
        }
    } else if upper == "BUILDREL" {
        *pos += 1;
        let op = parse_primary(tokens, pos, depth + 1);
        let over = parse_primary(tokens, pos, depth + 1);
        EqNode::Rel {
            op: Box::new(op),
            over: Some(Box::new(over)),
            under: None,
        }
    } else if upper == "BEGIN" {
        *pos += 1;
        parse_latex_environment(tokens, pos, depth + 1)
    } else if upper == "SQRT" {
        *pos += 1;
        let first = parse_primary(tokens, pos, depth + 1);
        if tokens
            .get(*pos)
            .map(|s| strip_bs(s).eq_ignore_ascii_case("OF"))
            .unwrap_or(false)
        {
            *pos += 1;
            let body = parse_primary(tokens, pos, depth + 1);
            EqNode::Root(Box::new(first), Box::new(body))
        } else {
            EqNode::Sqrt(Box::new(first))
        }
    } else if upper == "ROOT" {
        *pos += 1;
        let deg = parse_primary(tokens, pos, depth + 1);
        if tokens
            .get(*pos)
            .map(|s| strip_bs(s).eq_ignore_ascii_case("OF"))
            .unwrap_or(false)
        {
            *pos += 1;
        }
        let body = parse_primary(tokens, pos, depth + 1);
        EqNode::Root(Box::new(deg), Box::new(body))
    } else if upper == "LONGDIV" {
        *pos += 1;
        let divisor = parse_primary(tokens, pos, depth + 1);
        let dividend = if *pos < tokens.len()
            && tokens[*pos] != "}"
            && !strip_bs(&tokens[*pos]).eq_ignore_ascii_case("RIGHT")
        {
            parse_primary(tokens, pos, depth + 1)
        } else {
            EqNode::Symbol(String::new())
        };
        EqNode::LongDiv(Box::new(divisor), Box::new(dividend))
    } else if matches!(upper.as_str(), "LADDER" | "SLADDER") {
        let synthetic = upper == "SLADDER";
        *pos += 1;
        let m = parse_matrix_body(tokens, pos, MatrixKind::Plain, Vec::new(), depth + 1);
        let rows = if let EqNode::Matrix { rows, .. } = m {
            rows
        } else {
            Vec::new()
        };
        EqNode::Ladder { synthetic, rows }
    } else if matches!(upper.as_str(), "OVERBRACE" | "UNDERBRACE") {
        let over = upper == "OVERBRACE";
        *pos += 1;
        let body = if tokens.get(*pos).map(String::as_str) == Some("{") {
            *pos += 1;
            parse_seq(tokens, pos, StopCond::Brace, depth + 1)
        } else {
            parse_primary_inner(tokens, pos, false, depth + 1)
        };
        let mut annotation: Option<Box<EqNode>> = None;
        let body = match body {
            EqNode::SubSup {
                base,
                sub: None,
                sup: Some(s),
            } if over => {
                annotation = Some(s);
                *base
            }
            EqNode::SubSup {
                base,
                sub: Some(s),
                sup: None,
            } if !over => {
                annotation = Some(s);
                *base
            }
            other => other,
        };
        if annotation.is_none() && *pos < tokens.len() {
            let next = strip_bs(&tokens[*pos]);
            let matches_script = if over {
                next == "^" || next.eq_ignore_ascii_case("SUP") || next.eq_ignore_ascii_case("TO")
            } else {
                next == "_" || next.eq_ignore_ascii_case("SUB") || next.eq_ignore_ascii_case("FROM")
            };
            if matches_script {
                *pos += 1;
                annotation = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
            }
        }
        EqNode::BraceAnnotation {
            over,
            body: Box::new(body),
            annotation,
        }
    } else if matches!(
        upper.as_str(),
        "XARROW"
            | "XRIGHTARROW"
            | "XLEFTARROW"
            | "XLEFTRIGHTARROW"
            | "XLRARROW"
            | "XDOUBLEARROW"
            | "XRIGHTHARPOON"
    ) {
        *pos += 1;
        parse_ext_arrow(&upper, tokens, pos, depth + 1)
    } else if upper == "BENZENE" {
        *pos += 1;
        parse_benzene(tokens, pos, depth + 1)
    } else if matches!(
        upper.as_str(),
        "RING"
            | "HEXAGON"
            | "CYCLO"
            | "CYCLOPROPANE"
            | "CYCLOBUTANE"
            | "CYCLOPENTANE"
            | "CYCLOHEXANE"
    ) {
        *pos += 1;
        let default_sides = match upper.as_str() {
            "CYCLOPROPANE" => 3,
            "CYCLOBUTANE" => 4,
            "CYCLOPENTANE" => 5,
            _ => 6,
        };
        parse_chem_ring(default_sides, tokens, pos, depth + 1)
    } else if upper == "COLOR" {
        *pos += 1;
        let color_spec = parse_raw_group_string(tokens, pos);
        let color = parse_eq_color(&color_spec).unwrap_or(ColorRef::BLACK);
        let body = parse_primary(tokens, pos, depth + 1);
        EqNode::Colored {
            color,
            body: Box::new(body),
        }
    } else if upper == "SCALE" {
        *pos += 1;
        let scale_str = parse_raw_group_string(tokens, pos);
        let raw_val = scale_str
            .trim()
            .trim_end_matches('%')
            .parse::<f64>()
            .unwrap_or(100.0);
        let scale = if raw_val > 5.0 {
            raw_val / 100.0
        } else {
            raw_val
        }
        .clamp(0.25, 4.0);
        let body = parse_primary(tokens, pos, depth + 1);
        EqNode::Scaled {
            scale,
            body: Box::new(body),
        }
    } else if matches!(upper.as_str(), "BIGG" | "BIG" | "BIGL" | "BIGR") {
        *pos += 1;
        let body = parse_primary(tokens, pos, depth + 1);
        EqNode::Scaled {
            scale: 1.35,
            body: Box::new(body),
        }
    } else if upper == "NOT" {
        *pos += 1;
        let inner = parse_primary_inner(tokens, pos, false, depth + 1);
        if let EqNode::Symbol(ref s) = inner
            && let Some(neg) = lookup_negated_symbol(s)
        {
            EqNode::Symbol(neg.to_string())
        } else {
            EqNode::Decorated {
                kind: EqDecoration::Cancel,
                body: Box::new(inner),
            }
        }
    } else if matches!(upper.as_str(), "LSUB" | "LSUP") {
        // Prefix form: `LSUB {6} LSUP {12} C`
        let mut lsub: Option<Box<EqNode>> = None;
        let mut lsup: Option<Box<EqNode>> = None;
        while *pos < tokens.len() {
            let k = strip_bs(&tokens[*pos]).to_ascii_uppercase();
            if k == "LSUB" {
                *pos += 1;
                lsub = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
            } else if k == "LSUP" {
                *pos += 1;
                lsup = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
            } else {
                break;
            }
        }
        let target = parse_primary_inner(tokens, pos, false, depth + 1);
        EqNode::PreScript {
            base: Box::new(target),
            lsub,
            lsup,
        }
    } else if let Some(deco) = lookup_decoration(&tok) {
        *pos += 1;
        let body = parse_primary(tokens, pos, depth + 1);
        EqNode::Decorated {
            kind: deco,
            body: Box::new(body),
        }
    } else if let Some(style) = lookup_font_style(&tok) {
        *pos += 1;
        let body = parse_primary(tokens, pos, depth + 1);
        EqNode::Styled {
            style,
            body: Box::new(body),
        }
    } else if matches!(
        upper.as_str(),
        "MATRIX"
            | "PMATRIX"
            | "BMATRIX"
            | "CMATRIX"
            | "DMATRIX"
            | "ARRAY"
            | "EQALIGN"
            | "EQALIGNN"
            | "EQALIGNNUM"
            | "CASES"
    ) {
        let mut kind = match upper.as_str() {
            "PMATRIX" => MatrixKind::Paren,
            "BMATRIX" => MatrixKind::Bracket,
            "CMATRIX" => MatrixKind::Brace,
            "DMATRIX" => MatrixKind::Det,
            "CASES" => MatrixKind::Cases,
            "EQALIGN" => MatrixKind::EqAlign,
            "EQALIGNN" | "EQALIGNNUM" => MatrixKind::EqAlignNumbered,
            _ => MatrixKind::Plain,
        };
        *pos += 1;
        let mut col_aligns = parse_optional_col_aligns(tokens, pos, &mut kind);
        if upper == "ARRAY"
            && col_aligns.is_empty()
            && tokens.get(*pos).map(String::as_str) == Some("{")
        {
            let spec = parse_raw_group_string(tokens, pos);
            col_aligns = parse_col_align_spec(&spec);
        }
        parse_matrix_body(tokens, pos, kind, col_aligns, depth + 1)
    } else if upper == "PILE" {
        *pos += 1;
        let m = parse_matrix_body(tokens, pos, MatrixKind::Plain, Vec::new(), depth + 1);
        if let EqNode::Matrix { rows, .. } = m {
            EqNode::Pile(rows.into_iter().flatten().collect())
        } else {
            m
        }
    } else if matches!(upper.as_str(), "LPILE" | "RPILE" | "COL" | "LCOL" | "RCOL") {
        let align = match upper.as_str() {
            "LPILE" | "LCOL" => PileAlign::Left,
            "RPILE" | "RCOL" => PileAlign::Right,
            _ => PileAlign::Center,
        };
        *pos += 1;
        let m = parse_matrix_body(tokens, pos, MatrixKind::Plain, Vec::new(), depth + 1);
        let items = if let EqNode::Matrix { rows, .. } = m {
            rows.into_iter().flatten().collect()
        } else {
            Vec::new()
        };
        EqNode::AlignedPile { align, items }
    } else if let Some(mapped) = lookup_math_symbol(&tok) {
        *pos += 1;
        EqNode::Symbol(mapped.to_string())
    } else if let Some(func_name) = lookup_roman_function(&tok) {
        *pos += 1;
        EqNode::Styled {
            style: EqFontStyle::Roman,
            body: Box::new(EqNode::Symbol(func_name.to_string())),
        }
    } else {
        *pos += 1;
        EqNode::Symbol(kw.to_string())
    };

    // Postfix primes (`'`, `''`, `'''`)
    while *pos < tokens.len() {
        match tokens[*pos].as_str() {
            "'" => {
                *pos += 1;
                base = EqNode::Decorated {
                    kind: EqDecoration::Prime,
                    body: Box::new(base),
                };
            }
            "''" => {
                *pos += 1;
                base = EqNode::Decorated {
                    kind: EqDecoration::Dprime,
                    body: Box::new(base),
                };
            }
            "'''" => {
                *pos += 1;
                base = EqNode::Decorated {
                    kind: EqDecoration::Tprime,
                    body: Box::new(base),
                };
            }
            _ => break,
        }
    }

    // Check trailing subscript / superscript / stacked FROM-TO limits / postfix LSUB-LSUP
    let mut sub: Option<Box<EqNode>> = None;
    let mut sup: Option<Box<EqNode>> = None;
    let mut lsub: Option<Box<EqNode>> = None;
    let mut lsup: Option<Box<EqNode>> = None;
    let mut used_from_to = false;

    while *pos < tokens.len() {
        let next = strip_bs(&tokens[*pos]);
        if allow_outer_scripts && next.eq_ignore_ascii_case("FROM") {
            *pos += 1;
            used_from_to = true;
            sub = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
        } else if allow_outer_scripts && next.eq_ignore_ascii_case("TO") {
            *pos += 1;
            used_from_to = true;
            sup = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
        } else if allow_outer_scripts && (next == "_" || next.eq_ignore_ascii_case("SUB")) {
            *pos += 1;
            sub = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
        } else if allow_outer_scripts && (next == "^" || next.eq_ignore_ascii_case("SUP")) {
            *pos += 1;
            sup = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
        } else if allow_outer_scripts && next.eq_ignore_ascii_case("LSUB") {
            *pos += 1;
            lsub = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
        } else if allow_outer_scripts && next.eq_ignore_ascii_case("LSUP") {
            *pos += 1;
            lsup = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
        } else {
            break;
        }
    }

    if lsub.is_some() || lsup.is_some() {
        base = EqNode::PreScript {
            base: Box::new(base),
            lsub,
            lsup,
        };
    }

    if sub.is_some() || sup.is_some() {
        if used_from_to || is_stacked_big_op(&base) {
            EqNode::Limits {
                op: Box::new(base),
                from: sub,
                to: sup,
            }
        } else {
            EqNode::SubSup {
                base: Box::new(base),
                sub,
                sup,
            }
        }
    } else {
        base
    }
}

fn parse_benzene(tokens: &[String], pos: &mut usize, depth: usize) -> EqNode {
    if tokens.get(*pos).map(String::as_str) != Some("{") {
        return EqNode::Benzene {
            style: BenzeneStyle::AlternatingBonds,
            substituents: Vec::new(),
        };
    }
    *pos += 1; // consume '{'
    let mut style = BenzeneStyle::AlternatingBonds;
    let mut substituents = Vec::new();
    let mut auto_idx = 1u8;
    let mut cell_tokens: Vec<String> = Vec::new();
    let mut brace_depth = 1usize;

    let mut flush_entry = |entry_tokens: &[String]| {
        if entry_tokens.is_empty() {
            return;
        }
        let first_upper = entry_tokens[0].to_ascii_uppercase();
        if entry_tokens.len() == 1 && first_upper == "CIRCLE" {
            style = BenzeneStyle::Circle;
            return;
        }
        if entry_tokens.len() >= 3
            && entry_tokens[1] == "="
            && let Ok(idx) = entry_tokens[0].parse::<u8>()
            && (1..=6).contains(&idx)
        {
            let mut sub_pos = 0;
            let node = parse_seq(&entry_tokens[2..], &mut sub_pos, StopCond::Eof, depth + 1);
            substituents.push((idx, node));
            return;
        }
        if auto_idx <= 6 {
            let mut sub_pos = 0;
            let node = parse_seq(entry_tokens, &mut sub_pos, StopCond::Eof, depth + 1);
            substituents.push((auto_idx, node));
            auto_idx += 1;
        }
    };

    while *pos < tokens.len() && brace_depth > 0 {
        let tok = tokens[*pos].as_str();
        *pos += 1;
        match tok {
            "{" => {
                brace_depth += 1;
                cell_tokens.push(tok.to_string());
            }
            "}" => {
                brace_depth -= 1;
                if brace_depth == 0 {
                    break;
                }
                cell_tokens.push(tok.to_string());
            }
            "#" | "&" | ";" if brace_depth == 1 => {
                flush_entry(&cell_tokens);
                cell_tokens.clear();
            }
            _ => cell_tokens.push(tok.to_string()),
        }
    }
    flush_entry(&cell_tokens);

    EqNode::Benzene {
        style,
        substituents,
    }
}

fn parse_ext_arrow(cmd_upper: &str, tokens: &[String], pos: &mut usize, depth: usize) -> EqNode {
    let mut dir = match cmd_upper {
        "XLEFTARROW" => ExtArrowDir::Left,
        "XLEFTRIGHTARROW" | "XLRARROW" => ExtArrowDir::LeftRight,
        "XDOUBLEARROW" => ExtArrowDir::DoubleRight,
        _ => ExtArrowDir::Right,
    };

    // For generic `XARROW`, allow an optional leading arrow/direction token (`->`, `<-`, `<->`, `=>`, `<=>`).
    if cmd_upper == "XARROW" && *pos < tokens.len() {
        let peek = strip_bs(&tokens[*pos]);
        let mapped = match peek {
            "->" | "→" => Some(ExtArrowDir::Right),
            "<-" | "←" => Some(ExtArrowDir::Left),
            "<->" | "↔" => Some(ExtArrowDir::LeftRight),
            "=>" | "⇒" => Some(ExtArrowDir::DoubleRight),
            "<=>" | "⇔" => Some(ExtArrowDir::DoubleLeftRight),
            other
                if other.eq_ignore_ascii_case("RIGHT") || other.eq_ignore_ascii_case("RARROW") =>
            {
                Some(ExtArrowDir::Right)
            }
            other if other.eq_ignore_ascii_case("LEFT") || other.eq_ignore_ascii_case("LARROW") => {
                Some(ExtArrowDir::Left)
            }
            other
                if other.eq_ignore_ascii_case("BOTH") || other.eq_ignore_ascii_case("LRARROW") =>
            {
                Some(ExtArrowDir::LeftRight)
            }
            other if other.eq_ignore_ascii_case("DOUBLE") => Some(ExtArrowDir::DoubleRight),
            _ => None,
        };
        if let Some(d) = mapped {
            dir = d;
            *pos += 1;
        }
    }

    // Optional LaTeX-style `[below]` bracket argument.
    let mut under: Option<Box<EqNode>> = None;
    if tokens.get(*pos).map(String::as_str) == Some("[") {
        *pos += 1;
        let mut sub_tokens = Vec::new();
        let mut bracket_depth = 1usize;
        while *pos < tokens.len() && bracket_depth > 0 {
            let t = &tokens[*pos];
            *pos += 1;
            if t == "[" {
                bracket_depth += 1;
                sub_tokens.push(t.clone());
            } else if t == "]" {
                bracket_depth -= 1;
                if bracket_depth > 0 {
                    sub_tokens.push(t.clone());
                }
            } else {
                sub_tokens.push(t.clone());
            }
        }
        if !sub_tokens.is_empty() {
            let mut sub_pos = 0;
            let node = parse_seq(&sub_tokens, &mut sub_pos, StopCond::Eof, depth + 1);
            under = Some(Box::new(node));
        }
    }

    // Primary `{above}` label (or single token if no braces and not closing delimiter).
    let over = if *pos < tokens.len()
        && tokens[*pos] != "}"
        && !strip_bs(&tokens[*pos]).eq_ignore_ascii_case("RIGHT")
    {
        Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)))
    } else {
        None
    };

    // Optional second `{below}` group when no `[below]` was given.
    if under.is_none() && tokens.get(*pos).map(String::as_str) == Some("{") {
        under = Some(Box::new(parse_primary_inner(tokens, pos, false, depth + 1)));
    }

    EqNode::ExtArrow { dir, over, under }
}

fn parse_chem_ring(default_sides: u8, tokens: &[String], pos: &mut usize, depth: usize) -> EqNode {
    let mut sides = default_sides.clamp(3, 8);
    // Allow prefix side count before `{`, e.g. `CYCLO 5 { 1 = O }` or `RING 5`.
    if let Some(tok) = tokens.get(*pos)
        && let Ok(n) = tok.parse::<u8>()
        && (3..=8).contains(&n)
    {
        sides = n;
        *pos += 1;
    }

    if tokens.get(*pos).map(String::as_str) != Some("{") {
        return EqNode::ChemRing {
            sides,
            style: ChemRingStyle::Plain,
            substituents: Vec::new(),
        };
    }
    *pos += 1; // consume '{'

    let mut style = ChemRingStyle::Plain;
    let mut substituents = Vec::new();
    let mut auto_idx = 1u8;
    let mut cell_tokens: Vec<String> = Vec::new();
    let mut brace_depth = 1usize;
    let mut first_entry = true;

    let mut flush_entry = |entry_tokens: &[String]| {
        if entry_tokens.is_empty() {
            return;
        }
        let first_upper = entry_tokens[0].to_ascii_uppercase();
        if entry_tokens.len() == 1 {
            if first_upper == "CIRCLE" {
                style = ChemRingStyle::Circle;
                first_entry = false;
                return;
            }
            if first_upper == "DOUBLE" || first_upper == "AROMATIC" {
                style = ChemRingStyle::AlternatingBonds;
                first_entry = false;
                return;
            }
            if first_upper == "PLAIN" {
                style = ChemRingStyle::Plain;
                first_entry = false;
                return;
            }
            if first_entry
                && let Ok(n) = entry_tokens[0].parse::<u8>()
                && (3..=8).contains(&n)
            {
                sides = n;
                first_entry = false;
                return;
            }
        }
        first_entry = false;
        if entry_tokens.len() >= 3
            && entry_tokens[1] == "="
            && let Ok(idx) = entry_tokens[0].parse::<u8>()
            && (1..=sides).contains(&idx)
        {
            let mut sub_pos = 0;
            let node = parse_seq(&entry_tokens[2..], &mut sub_pos, StopCond::Eof, depth + 1);
            substituents.push((idx, node));
            return;
        }
        if auto_idx <= sides {
            let mut sub_pos = 0;
            let node = parse_seq(entry_tokens, &mut sub_pos, StopCond::Eof, depth + 1);
            substituents.push((auto_idx, node));
            auto_idx += 1;
        }
    };

    while *pos < tokens.len() && brace_depth > 0 {
        let tok = tokens[*pos].as_str();
        *pos += 1;
        match tok {
            "{" => {
                brace_depth += 1;
                cell_tokens.push(tok.to_string());
            }
            "}" => {
                brace_depth -= 1;
                if brace_depth == 0 {
                    break;
                }
                cell_tokens.push(tok.to_string());
            }
            "#" | "&" | ";" if brace_depth == 1 => {
                flush_entry(&cell_tokens);
                cell_tokens.clear();
            }
            _ => cell_tokens.push(tok.to_string()),
        }
    }
    flush_entry(&cell_tokens);

    EqNode::ChemRing {
        sides,
        style,
        substituents,
    }
}

fn parse_col_align_spec(spec: &str) -> Vec<MatrixColAlign> {
    let mut aligns = Vec::new();
    for ch in spec.chars() {
        match ch.to_ascii_lowercase() {
            'l' => aligns.push(MatrixColAlign::Left),
            'c' => aligns.push(MatrixColAlign::Center),
            'r' => aligns.push(MatrixColAlign::Right),
            _ => {}
        }
    }
    aligns
}

fn parse_optional_col_aligns(
    tokens: &[String],
    pos: &mut usize,
    kind: &mut MatrixKind,
) -> Vec<MatrixColAlign> {
    if tokens.get(*pos).map(String::as_str) != Some("[") {
        // Also support `EQALIGN NUMBER { ... }`
        if *kind == MatrixKind::EqAlign
            && let Some(tok) = tokens.get(*pos)
            && matches!(
                strip_bs(tok).to_ascii_uppercase().as_str(),
                "NUM" | "NUMBER" | "NUMBERED"
            )
        {
            *kind = MatrixKind::EqAlignNumbered;
            *pos += 1;
        }
        return Vec::new();
    }
    let save_pos = *pos;
    *pos += 1;
    let mut inner = String::new();
    let mut closed = false;
    while *pos < tokens.len() {
        let tok = &tokens[*pos];
        *pos += 1;
        if tok == "]" {
            closed = true;
            break;
        }
        inner.push_str(tok);
    }
    if !closed {
        *pos = save_pos;
        return Vec::new();
    }
    let trimmed = inner.trim();
    if *kind == MatrixKind::EqAlign
        && matches!(
            trimmed.to_ascii_uppercase().as_str(),
            "NUM" | "NUMBER" | "NUMBERED" | "EQNO"
        )
    {
        *kind = MatrixKind::EqAlignNumbered;
        return Vec::new();
    }
    let aligns = parse_col_align_spec(trimmed);
    if aligns.is_empty() {
        *pos = save_pos;
    }
    aligns
}

fn format_eq_tag(raw: &str) -> String {
    let t = raw.trim();
    if t.is_empty() {
        String::new()
    } else if t.starts_with('(') && t.ends_with(')') {
        t.to_string()
    } else {
        format!("({t})")
    }
}

fn parse_latex_environment(tokens: &[String], pos: &mut usize, depth: usize) -> EqNode {
    let env_name = parse_raw_group_string(tokens, pos);
    let trimmed_env = env_name.trim();
    let kind = match trimmed_env {
        "pmatrix" => MatrixKind::Paren,
        "bmatrix" => MatrixKind::Bracket,
        "Bmatrix" => MatrixKind::Brace,
        "vmatrix" | "Vmatrix" => MatrixKind::Det,
        "cases" => MatrixKind::Cases,
        "aligned" | "align*" | "eqnarray*" => MatrixKind::EqAlign,
        "align" | "eqnarray" => MatrixKind::EqAlignNumbered,
        _ => MatrixKind::Plain,
    };

    let mut col_aligns = Vec::new();
    if trimmed_env == "array" && tokens.get(*pos).map(String::as_str) == Some("{") {
        let spec = parse_raw_group_string(tokens, pos);
        col_aligns = parse_col_align_spec(&spec);
    }

    let mut rows: Vec<Vec<EqNode>> = Vec::new();
    let mut row_tags: Vec<Option<String>> = Vec::new();
    let mut cur_row: Vec<EqNode> = Vec::new();
    let mut cur_cell: Vec<EqNode> = Vec::new();
    let mut cur_tag: Option<String> = None;

    while *pos < tokens.len() && depth < MAX_PARSE_DEPTH {
        let tok = tokens[*pos].as_str();
        let kw = strip_bs(tok);
        if kw.eq_ignore_ascii_case("END") {
            *pos += 1;
            let _ = parse_raw_group_string(tokens, pos);
            break;
        }
        if kw.eq_ignore_ascii_case("TAG") || kw.eq_ignore_ascii_case("EQNO") {
            *pos += 1;
            let raw = parse_raw_group_string(tokens, pos);
            cur_tag = Some(format_eq_tag(&raw));
            continue;
        }
        if kw.eq_ignore_ascii_case("NOTAG") || kw.eq_ignore_ascii_case("NONUMBER") {
            *pos += 1;
            cur_tag = Some(String::new());
            continue;
        }
        match tok {
            "&" => {
                *pos += 1;
                cur_row.push(collapse_row(std::mem::take(&mut cur_cell)));
            }
            "\\\\" | "#" => {
                *pos += 1;
                cur_row.push(collapse_row(std::mem::take(&mut cur_cell)));
                rows.push(std::mem::take(&mut cur_row));
                row_tags.push(cur_tag.take());
            }
            _ => {
                cur_cell.push(parse_primary(tokens, pos, depth + 1));
            }
        }
    }
    if !cur_cell.is_empty() || !cur_row.is_empty() {
        cur_row.push(collapse_row(cur_cell));
        rows.push(cur_row);
        row_tags.push(cur_tag.take());
    }
    EqNode::Matrix {
        kind,
        rows,
        col_aligns,
        row_tags,
    }
}

fn parse_matrix_body(
    tokens: &[String],
    pos: &mut usize,
    kind: MatrixKind,
    col_aligns: Vec<MatrixColAlign>,
    depth: usize,
) -> EqNode {
    if tokens.get(*pos).map(String::as_str) != Some("{") || depth >= MAX_PARSE_DEPTH {
        return EqNode::Matrix {
            kind,
            rows: Vec::new(),
            col_aligns,
            row_tags: Vec::new(),
        };
    }
    *pos += 1; // consume '{'
    let mut rows: Vec<Vec<EqNode>> = Vec::new();
    let mut row_tags: Vec<Option<String>> = Vec::new();
    let mut cur_row: Vec<EqNode> = Vec::new();
    let mut cur_cell: Vec<EqNode> = Vec::new();
    let mut cur_tag: Option<String> = None;
    let mut brace_depth = 1usize;

    while *pos < tokens.len() && brace_depth > 0 {
        let tok = tokens[*pos].as_str();
        let kw = strip_bs(tok);
        match tok {
            "}" => {
                brace_depth -= 1;
                *pos += 1;
                if brace_depth == 0 {
                    break;
                }
            }
            "&" if brace_depth == 1 => {
                *pos += 1;
                cur_row.push(collapse_row(std::mem::take(&mut cur_cell)));
            }
            "#" | "\\\\" if brace_depth == 1 => {
                *pos += 1;
                cur_row.push(collapse_row(std::mem::take(&mut cur_cell)));
                rows.push(std::mem::take(&mut cur_row));
                row_tags.push(cur_tag.take());
            }
            _ if brace_depth == 1
                && (kw.eq_ignore_ascii_case("TAG") || kw.eq_ignore_ascii_case("EQNO")) =>
            {
                *pos += 1;
                let raw = parse_raw_group_string(tokens, pos);
                cur_tag = Some(format_eq_tag(&raw));
            }
            _ if brace_depth == 1
                && (kw.eq_ignore_ascii_case("NOTAG") || kw.eq_ignore_ascii_case("NONUMBER")) =>
            {
                *pos += 1;
                cur_tag = Some(String::new());
            }
            _ if brace_depth == 1 && kw.eq_ignore_ascii_case("OVER") => {
                *pos += 1;
                let num = cur_cell
                    .pop()
                    .unwrap_or_else(|| EqNode::Symbol(String::new()));
                let den = parse_primary(tokens, pos, depth + 1);
                cur_cell.push(EqNode::Frac(Box::new(num), Box::new(den)));
            }
            _ if brace_depth == 1 && kw.eq_ignore_ascii_case("ATOP") => {
                *pos += 1;
                let num = cur_cell
                    .pop()
                    .unwrap_or_else(|| EqNode::Symbol(String::new()));
                let den = parse_primary(tokens, pos, depth + 1);
                cur_cell.push(EqNode::Atop(Box::new(num), Box::new(den)));
            }
            _ if brace_depth == 1 && kw.eq_ignore_ascii_case("CHOOSE") => {
                *pos += 1;
                let num = cur_cell
                    .pop()
                    .unwrap_or_else(|| EqNode::Symbol(String::new()));
                let den = parse_primary(tokens, pos, depth + 1);
                cur_cell.push(EqNode::Binom(Box::new(num), Box::new(den)));
            }
            _ => {
                cur_cell.push(parse_primary(tokens, pos, depth + 1));
            }
        }
    }
    if !cur_cell.is_empty() || !cur_row.is_empty() {
        cur_row.push(collapse_row(cur_cell));
        rows.push(cur_row);
        row_tags.push(cur_tag.take());
    }
    EqNode::Matrix {
        kind,
        rows,
        col_aligns,
        row_tags,
    }
}

fn collapse_row(mut v: Vec<EqNode>) -> EqNode {
    if v.len() == 1
        && let Some(only) = v.pop()
    {
        only
    } else {
        EqNode::Row(v)
    }
}
