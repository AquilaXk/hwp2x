//! Bilingual Korean & English Math-to-Speech Accessibility Narrator for PDF/UA `/Alt`
//! and HTML ARIA `aria-label` generation from Hancom Equation Script v6.0 ASTs.
//!
//! Pure, deterministic, 100% WASM-safe Rust with zero `unsafe` and zero `std::time`.

use crate::renderer::equation::symbols::is_integral_glyph;
use crate::renderer::equation::{
    EqDecoration, EqNode, ExtArrowDir, MatrixKind, PhantomKind, parse_equation,
};

/// Target language locale for mathematical accessibility speech synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SpeechLocale {
    /// Korean natural mathematical reading (e.g. `"엑스 제곱 더하기 와이 제곱은 알 제곱"`).
    Ko,
    /// English natural mathematical reading (e.g. `"x squared plus y squared equals r squared"`).
    En,
}

/// Ready-to-emit accessibility metadata bundle for PDF/UA `/Alt` and ARIA `aria-label`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessibilitySpeech {
    pub locale: SpeechLocale,
    /// Natural prose suitable for PDF/UA `/Alt` attribute.
    pub pdf_ua_alt: String,
    /// Natural prose suitable for HTML/SVG `aria-label` attribute.
    pub aria_label: String,
    /// Original Hancom Equation Script source.
    pub raw_script: String,
}

/// Convert a Hancom Equation Script v6.0 string into natural Korean or English screen-reader prose.
pub fn equation_to_speech(script: &str, locale: SpeechLocale) -> String {
    let ast = parse_equation(script);
    normalize_whitespace(&node_to_speech(&ast, locale))
}

/// Build PDF/UA `/Alt` and ARIA `aria-label` accessibility metadata for an equation script.
pub fn equation_accessibility_attrs(script: &str, locale: SpeechLocale) -> AccessibilitySpeech {
    let spoken = equation_to_speech(script, locale);
    AccessibilitySpeech {
        locale,
        pdf_ua_alt: spoken.clone(),
        aria_label: spoken,
        raw_script: script.to_string(),
    }
}

/// Convert a parsed [`EqNode`] AST into natural screen-reader prose for the requested [`SpeechLocale`].
pub fn node_to_speech(node: &EqNode, locale: SpeechLocale) -> String {
    normalize_whitespace(&speak_node(node, locale, false))
}

/// Returns `true` if the last Hangul syllable or digit in `text` ends with a Korean coda (batchim).
fn korean_has_batchim(text: &str) -> bool {
    let Some(last) = text.trim_end().chars().last() else {
        return false;
    };
    if ('\u{AC00}'..='\u{D7A3}').contains(&last) {
        return !(u32::from(last) - 0xAC00).is_multiple_of(28);
    }
    matches!(last, '0' | '1' | '3' | '6' | '7' | '8')
}

/// Append the Korean topic particle `은`/`는` directly onto the last word in `out`.
fn append_korean_equals_particle(parts: &mut Vec<String>) {
    if let Some(last) = parts.last_mut()
        && !last.is_empty()
    {
        let particle = if korean_has_batchim(last) {
            "은"
        } else {
            "는"
        };
        last.push_str(particle);
        return;
    }
    parts.push("같다".to_string());
}

fn is_unary_context(prev: Option<&EqNode>) -> bool {
    let Some(p) = prev else {
        return true;
    };
    match p {
        EqNode::Symbol(s) => matches!(
            s.as_str(),
            "=" | "≠"
                | "<"
                | ">"
                | "≤"
                | "≥"
                | "≈"
                | "≡"
                | "+"
                | "-"
                | "−"
                | "±"
                | "∓"
                | "×"
                | "·"
                | "÷"
                | "("
                | "["
                | "{"
                | ","
                | ";"
                | ":"
                | "→"
                | "⇒"
                | "⇔"
        ),
        EqNode::Rel { .. } | EqNode::ExtArrow { .. } => true,
        _ => false,
    }
}

fn is_plain_symbol(node: &EqNode, expected: &str) -> bool {
    match node {
        EqNode::Symbol(s) => s == expected,
        EqNode::Row(items) if items.len() == 1 => is_plain_symbol(&items[0], expected),
        _ => false,
    }
}

fn speak_node(node: &EqNode, locale: SpeechLocale, unary: bool) -> String {
    match node {
        EqNode::Symbol(s) => speak_symbol(s, locale, unary),
        EqNode::Text(t) => t.trim().to_string(),
        EqNode::Space { .. } => String::new(),
        EqNode::Styled { body, .. }
        | EqNode::Colored { body, .. }
        | EqNode::Scaled { body, .. } => speak_node(body, locale, unary),
        EqNode::Phantom { kind, body } => match kind {
            PhantomKind::Full => String::new(),
            PhantomKind::Horizontal | PhantomKind::Vertical => speak_node(body, locale, unary),
        },
        EqNode::Row(children) => speak_row(children, locale),
        EqNode::Frac(num, den) => {
            let n = speak_node(num, locale, false);
            let d = speak_node(den, locale, false);
            match locale {
                SpeechLocale::Ko => format!("분자 {n} 나누기 분모 {d}"),
                SpeechLocale::En => format!("fraction {n} over {d}"),
            }
        }
        EqNode::Atop(top, bot) => {
            let t = speak_node(top, locale, false);
            let b = speak_node(bot, locale, false);
            match locale {
                SpeechLocale::Ko => format!("{t} 위 {b}"),
                SpeechLocale::En => format!("{t} above {b}"),
            }
        }
        EqNode::Binom(n, k) => {
            let ns = speak_node(n, locale, false);
            let ks = speak_node(k, locale, false);
            match locale {
                SpeechLocale::Ko => format!("{ns} 콤비네이션 {ks}"),
                SpeechLocale::En => format!("{ns} choose {ks}"),
            }
        }
        EqNode::Sqrt(body) => {
            let b = speak_node(body, locale, false);
            match locale {
                SpeechLocale::Ko => format!("제곱근 {b}"),
                SpeechLocale::En => format!("square root of {b}"),
            }
        }
        EqNode::Root(idx, body) => {
            let b = speak_node(body, locale, false);
            if is_plain_symbol(idx, "3") {
                match locale {
                    SpeechLocale::Ko => format!("세제곱근 {b}"),
                    SpeechLocale::En => format!("cube root of {b}"),
                }
            } else if is_plain_symbol(idx, "2") {
                match locale {
                    SpeechLocale::Ko => format!("제곱근 {b}"),
                    SpeechLocale::En => format!("square root of {b}"),
                }
            } else {
                let i = speak_node(idx, locale, false);
                match locale {
                    SpeechLocale::Ko => format!("{i} 제곱근 {b}"),
                    SpeechLocale::En => format!("{i}-th root of {b}"),
                }
            }
        }
        EqNode::SubSup { base, sub, sup } => {
            speak_subsup(base, sub.as_deref(), sup.as_deref(), locale)
        }
        EqNode::PreScript { base, lsub, lsup } => {
            let b = speak_node(base, locale, false);
            let mut parts = Vec::new();
            if let Some(ls) = lsup {
                let s = speak_node(ls, locale, false);
                match locale {
                    SpeechLocale::Ko => parts.push(format!("왼쪽 위 첨자 {s}")),
                    SpeechLocale::En => parts.push(format!("left superscript {s}")),
                }
            }
            if let Some(lb) = lsub {
                let s = speak_node(lb, locale, false);
                match locale {
                    SpeechLocale::Ko => parts.push(format!("왼쪽 아래 첨자 {s}")),
                    SpeechLocale::En => parts.push(format!("left subscript {s}")),
                }
            }
            parts.push(b);
            parts.join(" ")
        }
        EqNode::Limits { op, from, to } => speak_limits(op, from.as_deref(), to.as_deref(), locale),
        EqNode::Rel { op, over, under } => {
            let mut parts = vec![speak_node(op, locale, false)];
            if let Some(ov) = over {
                let s = speak_node(ov, locale, false);
                match locale {
                    SpeechLocale::Ko => parts.push(format!("위 {s}")),
                    SpeechLocale::En => parts.push(format!("with {s} above")),
                }
            }
            if let Some(un) = under {
                let s = speak_node(un, locale, false);
                match locale {
                    SpeechLocale::Ko => parts.push(format!("아래 {s}")),
                    SpeechLocale::En => parts.push(format!("with {s} below")),
                }
            }
            parts.join(" ")
        }
        EqNode::BraceAnnotation {
            over,
            body,
            annotation,
        } => {
            let b = speak_node(body, locale, false);
            if let Some(ann) = annotation {
                let a = speak_node(ann, locale, false);
                match (locale, *over) {
                    (SpeechLocale::Ko, true) => format!("위 중괄호 {b}, 설명 {a}"),
                    (SpeechLocale::Ko, false) => format!("아래 중괄호 {b}, 설명 {a}"),
                    (SpeechLocale::En, true) => format!("overbrace {b} labeled {a}"),
                    (SpeechLocale::En, false) => format!("underbrace {b} labeled {a}"),
                }
            } else {
                b
            }
        }
        EqNode::ExtArrow { dir, over, under } => {
            let base = match (locale, dir) {
                (SpeechLocale::Ko, ExtArrowDir::Right | ExtArrowDir::DoubleRight) => {
                    "오른쪽 화살표"
                }
                (SpeechLocale::Ko, ExtArrowDir::Left | ExtArrowDir::DoubleLeft) => "왼쪽 화살표",
                (SpeechLocale::Ko, ExtArrowDir::LeftRight | ExtArrowDir::DoubleLeftRight) => {
                    "양쪽 화살표"
                }
                (SpeechLocale::En, ExtArrowDir::Right) => "right arrow",
                (SpeechLocale::En, ExtArrowDir::Left) => "left arrow",
                (SpeechLocale::En, ExtArrowDir::LeftRight) => "left right arrow",
                (SpeechLocale::En, ExtArrowDir::DoubleRight) => "double right arrow",
                (SpeechLocale::En, ExtArrowDir::DoubleLeft) => "double left arrow",
                (SpeechLocale::En, ExtArrowDir::DoubleLeftRight) => "double left right arrow",
            };
            let mut parts = vec![base.to_string()];
            if let Some(ov) = over {
                let s = speak_node(ov, locale, false);
                match locale {
                    SpeechLocale::Ko => parts.push(format!("위 {s}")),
                    SpeechLocale::En => parts.push(format!("with {s} above")),
                }
            }
            if let Some(un) = under {
                let s = speak_node(un, locale, false);
                match locale {
                    SpeechLocale::Ko => parts.push(format!("아래 {s}")),
                    SpeechLocale::En => parts.push(format!("with {s} below")),
                }
            }
            parts.join(" ")
        }
        EqNode::Delimited { left, right, body } => speak_delimited(left, right, body, locale),
        EqNode::Matrix { kind, rows, .. } => speak_matrix(*kind, rows, locale),
        EqNode::Pile(items) | EqNode::AlignedPile { items, .. } => items
            .iter()
            .map(|it| speak_node(it, locale, false))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        EqNode::LongDiv(divisor, dividend) => {
            let d1 = speak_node(dividend, locale, false);
            let d2 = speak_node(divisor, locale, false);
            match locale {
                SpeechLocale::Ko => format!("{d1} 나누기 {d2}"),
                SpeechLocale::En => format!("{d1} divided by {d2}"),
            }
        }
        EqNode::Ladder { rows, .. } => {
            let spoken_rows: Vec<String> = rows
                .iter()
                .map(|r| {
                    r.iter()
                        .map(|c| speak_node(c, locale, false))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .collect();
            match locale {
                SpeechLocale::Ko => format!("조립제법 {}", spoken_rows.join("; ")),
                SpeechLocale::En => format!("synthetic division {}", spoken_rows.join("; ")),
            }
        }
        EqNode::Benzene { .. } => match locale {
            SpeechLocale::Ko => "벤젠 고리".to_string(),
            SpeechLocale::En => "benzene ring".to_string(),
        },
        EqNode::ChemRing { sides, .. } => match locale {
            SpeechLocale::Ko => format!("{sides}각형 화학 고리"),
            SpeechLocale::En => format!("{sides}-membered chemical ring"),
        },
        EqNode::Decorated { kind, body } => speak_decorated(*kind, body, locale),
    }
}

fn speak_row(children: &[EqNode], locale: SpeechLocale) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(children.len());
    for (i, child) in children.iter().enumerate() {
        let prev = if i > 0 { Some(&children[i - 1]) } else { None };
        // Special-case Korean `=` topic particle (`은`/`는`) attached naturally to preceding word
        if locale == SpeechLocale::Ko && is_plain_symbol(child, "=") {
            append_korean_equals_particle(&mut parts);
            continue;
        }
        let unary = is_unary_context(prev);
        let spoken = speak_node(child, locale, unary);
        if !spoken.is_empty() {
            parts.push(spoken);
        }
    }
    parts.join(" ")
}

fn speak_subsup(
    base: &EqNode,
    sub: Option<&EqNode>,
    sup: Option<&EqNode>,
    locale: SpeechLocale,
) -> String {
    let base_s = speak_node(base, locale, false);
    let mut out = base_s;

    if let Some(sub_node) = sub {
        let sub_s = speak_node(sub_node, locale, false);
        if !sub_s.is_empty() {
            out = match locale {
                SpeechLocale::Ko => format!("{out} 아래 첨자 {sub_s}"),
                SpeechLocale::En => format!("{out} subscript {sub_s}"),
            };
        }
    }

    if let Some(sup_node) = sup {
        if is_plain_symbol(sup_node, "2") {
            out = match locale {
                SpeechLocale::Ko => format!("{out} 제곱"),
                SpeechLocale::En => format!("{out} squared"),
            };
        } else if is_plain_symbol(sup_node, "3") {
            out = match locale {
                SpeechLocale::Ko => format!("{out} 세제곱"),
                SpeechLocale::En => format!("{out} cubed"),
            };
        } else {
            let sup_s = speak_node(sup_node, locale, false);
            if !sup_s.is_empty() {
                out = match locale {
                    SpeechLocale::Ko => {
                        if sup_s.ends_with("제곱") {
                            format!("{out}의 {sup_s} 승")
                        } else {
                            format!("{out}의 {sup_s} 제곱")
                        }
                    }
                    SpeechLocale::En => format!("{out} to the power of {sup_s}"),
                };
            }
        }
    }
    out
}

fn speak_limits(
    op: &EqNode,
    from: Option<&EqNode>,
    to: Option<&EqNode>,
    locale: SpeechLocale,
) -> String {
    let op_str = match op {
        EqNode::Symbol(s) => s.as_str(),
        _ => "",
    };

    let op_name = if is_integral_glyph(op_str) {
        match (locale, op_str) {
            (SpeechLocale::Ko, "∬") => "이중 적분".to_string(),
            (SpeechLocale::Ko, "∭") => "삼중 적분".to_string(),
            (SpeechLocale::Ko, "∮" | "∯" | "∰") => "선적분".to_string(),
            (SpeechLocale::Ko, _) => "적분".to_string(),
            (SpeechLocale::En, "∬") => "double integral".to_string(),
            (SpeechLocale::En, "∭") => "triple integral".to_string(),
            (SpeechLocale::En, "∮" | "∯" | "∰") => "contour integral".to_string(),
            (SpeechLocale::En, _) => "integral".to_string(),
        }
    } else if op_str == "∑" {
        match locale {
            SpeechLocale::Ko => "합".to_string(),
            SpeechLocale::En => "sum".to_string(),
        }
    } else if op_str == "∏" {
        match locale {
            SpeechLocale::Ko => "곱".to_string(),
            SpeechLocale::En => "product".to_string(),
        }
    } else if matches!(op_str, "lim" | "Lim") {
        let base_lim = match locale {
            SpeechLocale::Ko => "극한",
            SpeechLocale::En => "limit",
        };
        return if let Some(f) = from {
            let fs = speak_node(f, locale, false);
            match locale {
                SpeechLocale::Ko => format!("{base_lim} {fs} 일 때"),
                SpeechLocale::En => format!("{base_lim} as {fs}"),
            }
        } else {
            base_lim.to_string()
        };
    } else {
        speak_node(op, locale, false)
    };

    let mut parts = vec![op_name];
    if let Some(f) = from {
        let fs = speak_node(f, locale, false);
        match locale {
            SpeechLocale::Ko => parts.push(format!("{fs} 부터")),
            SpeechLocale::En => parts.push(format!("from {fs}")),
        }
    }
    if let Some(t) = to {
        let ts = speak_node(t, locale, false);
        match locale {
            SpeechLocale::Ko => parts.push(format!("{ts} 까지")),
            SpeechLocale::En => parts.push(format!("to {ts}")),
        }
    }
    parts.join(" ")
}

fn speak_delimited(left: &str, right: &str, body: &EqNode, locale: SpeechLocale) -> String {
    let b = speak_node(body, locale, false);
    let l = left.trim().trim_start_matches('\\');
    let r = right.trim().trim_start_matches('\\');
    match (l, r) {
        ("|" | "vert", "|" | "vert") => match locale {
            SpeechLocale::Ko => format!("절댓값 {b}"),
            SpeechLocale::En => format!("absolute value of {b}"),
        },
        ("||" | "dvert" | "‖", "||" | "dvert" | "‖") => match locale {
            SpeechLocale::Ko => format!("노름 {b}"),
            SpeechLocale::En => format!("norm of {b}"),
        },
        ("lfloor" | "⌊", "rfloor" | "⌋") => match locale {
            SpeechLocale::Ko => format!("바닥 함수 {b}"),
            SpeechLocale::En => format!("floor of {b}"),
        },
        ("lceil" | "⌈", "rceil" | "⌉") => match locale {
            SpeechLocale::Ko => format!("천장 함수 {b}"),
            SpeechLocale::En => format!("ceiling of {b}"),
        },
        ("(", ")") => match locale {
            SpeechLocale::Ko => format!("괄호 열고 {b} 괄호 닫고"),
            SpeechLocale::En => format!("open parenthesis {b} close parenthesis"),
        },
        ("[", "]") => match locale {
            SpeechLocale::Ko => format!("대괄호 열고 {b} 대괄호 닫고"),
            SpeechLocale::En => format!("open bracket {b} close bracket"),
        },
        ("{" | "lbrace", "}" | "rbrace") => match locale {
            SpeechLocale::Ko => format!("중괄호 열고 {b} 중괄호 닫고"),
            SpeechLocale::En => format!("open brace {b} close brace"),
        },
        ("<" | "langle" | "⟨", ">" | "rangle" | "⟩") => match locale {
            SpeechLocale::Ko => format!("꺾쇠 괄호 {b}"),
            SpeechLocale::En => format!("angle bracket {b}"),
        },
        _ => b,
    }
}

fn speak_matrix(kind: MatrixKind, rows: &[Vec<EqNode>], locale: SpeechLocale) -> String {
    let row_count = rows.len();
    let col_count = rows.iter().map(Vec::len).max().unwrap_or(0);

    if kind == MatrixKind::Cases {
        let clauses: Vec<String> = rows
            .iter()
            .enumerate()
            .map(|(idx, row)| {
                let cells: Vec<String> = row
                    .iter()
                    .map(|c| speak_node(c, locale, false))
                    .filter(|s| !s.is_empty())
                    .collect();
                match locale {
                    SpeechLocale::Ko => format!("경우 {}: {}", idx + 1, cells.join(", 조건 ")),
                    SpeechLocale::En => format!("case {}: {}", idx + 1, cells.join(" when ")),
                }
            })
            .collect();
        return match locale {
            SpeechLocale::Ko => format!("경우 나누기, {}", clauses.join("; ")),
            SpeechLocale::En => format!("piecewise cases, {}", clauses.join("; ")),
        };
    }

    if matches!(kind, MatrixKind::EqAlign | MatrixKind::EqAlignNumbered) {
        let lines: Vec<String> = rows
            .iter()
            .map(|row| {
                row.iter()
                    .map(|c| speak_node(c, locale, false))
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect();
        return match locale {
            SpeechLocale::Ko => format!("연립 수식, {}", lines.join("; ")),
            SpeechLocale::En => format!("aligned equations, {}", lines.join("; ")),
        };
    }

    let kind_label = match (locale, kind) {
        (SpeechLocale::Ko, MatrixKind::Det) => format!("{row_count}행 {col_count}열 행렬식"),
        (SpeechLocale::Ko, _) => format!("{row_count}행 {col_count}열 행렬"),
        (SpeechLocale::En, MatrixKind::Det) => format!("{row_count} by {col_count} determinant"),
        (SpeechLocale::En, _) => format!("{row_count} by {col_count} matrix"),
    };

    let row_speeches: Vec<String> = rows
        .iter()
        .enumerate()
        .map(|(r_idx, row)| {
            let cells: Vec<String> = row.iter().map(|c| speak_node(c, locale, false)).collect();
            match locale {
                SpeechLocale::Ko => format!("{}행 {}", r_idx + 1, cells.join(", ")),
                SpeechLocale::En => format!("row {}: {}", r_idx + 1, cells.join(", ")),
            }
        })
        .collect();

    match locale {
        SpeechLocale::Ko => format!("{kind_label}, {}", row_speeches.join(", ")),
        SpeechLocale::En => format!("{kind_label}, {}", row_speeches.join("; ")),
    }
}

fn speak_decorated(kind: EqDecoration, body: &EqNode, locale: SpeechLocale) -> String {
    let b = speak_node(body, locale, false);
    match (locale, kind) {
        (SpeechLocale::Ko, EqDecoration::Vec) => format!("벡터 {b}"),
        (SpeechLocale::Ko, EqDecoration::Hat) => format!("{b} 햇"),
        (SpeechLocale::Ko, EqDecoration::Bar | EqDecoration::Overline) => format!("{b} 바"),
        (SpeechLocale::Ko, EqDecoration::Tilde) => format!("{b} 틸드"),
        (SpeechLocale::Ko, EqDecoration::Dot) => format!("{b} 닷"),
        (SpeechLocale::Ko, EqDecoration::Ddot) => format!("{b} 더블 닷"),
        (SpeechLocale::Ko, EqDecoration::Prime) => format!("{b} 프라임"),
        (SpeechLocale::Ko, EqDecoration::Dprime) => format!("{b} 더블 프라임"),
        (SpeechLocale::Ko, EqDecoration::Tprime) => format!("{b} 트리플 프라임"),
        (SpeechLocale::Ko, EqDecoration::Under | EqDecoration::Underline) => format!("밑줄 {b}"),
        (SpeechLocale::Ko, EqDecoration::Cancel) => format!("취소선 {b}"),
        (SpeechLocale::Ko, EqDecoration::Box) => format!("상자 {b}"),
        (SpeechLocale::Ko, _) => b,
        (SpeechLocale::En, EqDecoration::Vec) => format!("vector {b}"),
        (SpeechLocale::En, EqDecoration::Hat) => format!("{b} hat"),
        (SpeechLocale::En, EqDecoration::Bar | EqDecoration::Overline) => format!("{b} bar"),
        (SpeechLocale::En, EqDecoration::Tilde) => format!("{b} tilde"),
        (SpeechLocale::En, EqDecoration::Dot) => format!("{b} dot"),
        (SpeechLocale::En, EqDecoration::Ddot) => format!("{b} double dot"),
        (SpeechLocale::En, EqDecoration::Prime) => format!("{b} prime"),
        (SpeechLocale::En, EqDecoration::Dprime) => format!("{b} double prime"),
        (SpeechLocale::En, EqDecoration::Tprime) => format!("{b} triple prime"),
        (SpeechLocale::En, EqDecoration::Under | EqDecoration::Underline) => {
            format!("underlined {b}")
        }
        (SpeechLocale::En, EqDecoration::Cancel) => format!("cancelled {b}"),
        (SpeechLocale::En, EqDecoration::Box) => format!("boxed {b}"),
        (SpeechLocale::En, _) => b,
    }
}

fn speak_symbol(sym: &str, locale: SpeechLocale, unary: bool) -> String {
    let s = sym.trim();
    if s.is_empty() {
        return String::new();
    }

    // Operators, relations, Greek letters, Roman functions, calculus & set symbols
    if let Some(direct) = lookup_speech_symbol(s, locale, unary) {
        return direct.to_string();
    }

    // Multi-character mixed tokens like "4ac", "2a", "dx", "12"
    if s.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return speak_number(s, locale);
    }

    if s.len() > 1 && s.chars().all(|c| c.is_ascii_alphanumeric()) {
        return split_alphanumeric_token(s, locale);
    }

    // Single ASCII letter
    if s.len() == 1 {
        let ch = s.chars().next().unwrap_or(' ');
        if ch.is_ascii_alphabetic() {
            return match locale {
                SpeechLocale::Ko => korean_latin_letter(ch).to_string(),
                SpeechLocale::En => ch.to_string(),
            };
        }
    }

    s.to_string()
}

fn split_alphanumeric_token(tok: &str, locale: SpeechLocale) -> String {
    let mut out = Vec::new();
    let chars: Vec<char> = tok.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let num_str: String = chars[start..i].iter().collect();
            out.push(speak_number(&num_str, locale));
        } else {
            let c = chars[i];
            match locale {
                SpeechLocale::Ko => out.push(korean_latin_letter(c).to_string()),
                SpeechLocale::En => out.push(c.to_string()),
            }
            i += 1;
        }
    }
    out.join(" ")
}

fn speak_number(num: &str, locale: SpeechLocale) -> String {
    match locale {
        SpeechLocale::En => num.to_string(),
        SpeechLocale::Ko => match num {
            "0" => "영".to_string(),
            "1" => "일".to_string(),
            "2" => "이".to_string(),
            "3" => "삼".to_string(),
            "4" => "사".to_string(),
            "5" => "오".to_string(),
            "6" => "육".to_string(),
            "7" => "칠".to_string(),
            "8" => "팔".to_string(),
            "9" => "구".to_string(),
            "10" => "십".to_string(),
            other => other.to_string(),
        },
    }
}

fn korean_latin_letter(c: char) -> &'static str {
    match c.to_ascii_lowercase() {
        'a' => "에이",
        'b' => "비",
        'c' => "씨",
        'd' => "디",
        'e' => "이",
        'f' => "에프",
        'g' => "지",
        'h' => "에이치",
        'i' => "아이",
        'j' => "제이",
        'k' => "케이",
        'l' => "엘",
        'm' => "엠",
        'n' => "엔",
        'o' => "오",
        'p' => "피",
        'q' => "큐",
        'r' => "알",
        's' => "에스",
        't' => "티",
        'u' => "유",
        'v' => "브이",
        'w' => "더블유",
        'x' => "엑스",
        'y' => "와이",
        'z' => "제트",
        _ => "",
    }
}

fn lookup_speech_symbol(sym: &str, locale: SpeechLocale, unary: bool) -> Option<&'static str> {
    match (locale, sym) {
        // Arithmetic & binary operators
        (SpeechLocale::Ko, "+") => Some(if unary { "플러스" } else { "더하기" }),
        (SpeechLocale::En, "+") => Some(if unary { "positive" } else { "plus" }),
        (SpeechLocale::Ko, "-" | "−") => Some(if unary { "마이너스" } else { "빼기" }),
        (SpeechLocale::En, "-" | "−") => Some(if unary { "negative" } else { "minus" }),
        (SpeechLocale::Ko, "±") => Some("플러스 마이너스"),
        (SpeechLocale::En, "±") => Some("plus or minus"),
        (SpeechLocale::Ko, "∓") => Some("마이너스 플러스"),
        (SpeechLocale::En, "∓") => Some("minus or plus"),
        (SpeechLocale::Ko, "×" | "·" | "*") => Some("곱하기"),
        (SpeechLocale::En, "×" | "·" | "*") => Some("times"),
        (SpeechLocale::Ko, "÷") => Some("나누기"),
        (SpeechLocale::En, "÷") => Some("divided by"),

        // Relations
        (SpeechLocale::Ko, "=") => Some("같다"),
        (SpeechLocale::En, "=") => Some("equals"),
        (SpeechLocale::Ko, "≠") => Some("같지 않다"),
        (SpeechLocale::En, "≠") => Some("is not equal to"),
        (SpeechLocale::Ko, "<") => Some("보다 작다"),
        (SpeechLocale::En, "<") => Some("is less than"),
        (SpeechLocale::Ko, ">") => Some("보다 크다"),
        (SpeechLocale::En, ">") => Some("is greater than"),
        (SpeechLocale::Ko, "≤") => Some("이하"),
        (SpeechLocale::En, "≤") => Some("is less than or equal to"),
        (SpeechLocale::Ko, "≥") => Some("이상"),
        (SpeechLocale::En, "≥") => Some("is greater than or equal to"),
        (SpeechLocale::Ko, "≈") => Some("근사적으로 같다"),
        (SpeechLocale::En, "≈") => Some("is approximately equal to"),
        (SpeechLocale::Ko, "≡") => Some("합동"),
        (SpeechLocale::En, "≡") => Some("is congruent to"),
        (SpeechLocale::Ko, "∝") => Some("비례한다"),
        (SpeechLocale::En, "∝") => Some("is proportional to"),

        // Arrows & logic & sets
        (SpeechLocale::Ko, "→" | "⟶") => Some("화살표"),
        (SpeechLocale::En, "→" | "⟶") => Some("approaches"),
        (SpeechLocale::Ko, "⇒" | "⟹") => Some("이면"),
        (SpeechLocale::En, "⇒" | "⟹") => Some("implies"),
        (SpeechLocale::Ko, "⇔" | "⟺") => Some("필요충분조건"),
        (SpeechLocale::En, "⇔" | "⟺") => Some("if and only if"),
        (SpeechLocale::Ko, "∈") => Some("원소이다"),
        (SpeechLocale::En, "∈") => Some("is an element of"),
        (SpeechLocale::Ko, "∉") => Some("원소가 아니다"),
        (SpeechLocale::En, "∉") => Some("is not an element of"),
        (SpeechLocale::Ko, "⊂") => Some("진부분집합"),
        (SpeechLocale::En, "⊂") => Some("is a subset of"),
        (SpeechLocale::Ko, "⊆") => Some("부분집합"),
        (SpeechLocale::En, "⊆") => Some("is a subset of or equal to"),
        (SpeechLocale::Ko, "∪") => Some("합집합"),
        (SpeechLocale::En, "∪") => Some("union"),
        (SpeechLocale::Ko, "∩") => Some("교집합"),
        (SpeechLocale::En, "∩") => Some("intersection"),
        (SpeechLocale::Ko, "∅") => Some("공집합"),
        (SpeechLocale::En, "∅") => Some("empty set"),
        (SpeechLocale::Ko, "∀") => Some("모든"),
        (SpeechLocale::En, "∀") => Some("for all"),
        (SpeechLocale::Ko, "∃") => Some("존재한다"),
        (SpeechLocale::En, "∃") => Some("there exists"),
        (SpeechLocale::Ko, "∴") => Some("따라서"),
        (SpeechLocale::En, "∴") => Some("therefore"),
        (SpeechLocale::Ko, "∵") => Some("왜냐하면"),
        (SpeechLocale::En, "∵") => Some("because"),

        // Calculus & big operators (bare)
        (SpeechLocale::Ko, "∞") => Some("무한대"),
        (SpeechLocale::En, "∞") => Some("infinity"),
        (SpeechLocale::Ko, "∂") => Some("편미분"),
        (SpeechLocale::En, "∂") => Some("partial derivative"),
        (SpeechLocale::Ko, "∇") => Some("나블라"),
        (SpeechLocale::En, "∇") => Some("nabla"),
        (SpeechLocale::Ko, "∫") => Some("적분"),
        (SpeechLocale::En, "∫") => Some("integral"),
        (SpeechLocale::Ko, "∬") => Some("이중 적분"),
        (SpeechLocale::En, "∬") => Some("double integral"),
        (SpeechLocale::Ko, "∭") => Some("삼중 적분"),
        (SpeechLocale::En, "∭") => Some("triple integral"),
        (SpeechLocale::Ko, "∮") => Some("선적분"),
        (SpeechLocale::En, "∮") => Some("contour integral"),
        (SpeechLocale::Ko, "∑") => Some("합"),
        (SpeechLocale::En, "∑") => Some("sum"),
        (SpeechLocale::Ko, "∏") => Some("곱"),
        (SpeechLocale::En, "∏") => Some("product"),
        (SpeechLocale::Ko, "°") => Some("도"),
        (SpeechLocale::En, "°") => Some("degrees"),

        // Roman functions
        (SpeechLocale::Ko, "sin") => Some("사인"),
        (SpeechLocale::En, "sin") => Some("sine"),
        (SpeechLocale::Ko, "cos") => Some("코사인"),
        (SpeechLocale::En, "cos") => Some("cosine"),
        (SpeechLocale::Ko, "tan") => Some("탄젠트"),
        (SpeechLocale::En, "tan") => Some("tangent"),
        (SpeechLocale::Ko, "cot") => Some("코탄젠트"),
        (SpeechLocale::En, "cot") => Some("cotangent"),
        (SpeechLocale::Ko, "sec") => Some("시컨트"),
        (SpeechLocale::En, "sec") => Some("secant"),
        (SpeechLocale::Ko, "csc") => Some("코시컨트"),
        (SpeechLocale::En, "csc") => Some("cosecant"),
        (SpeechLocale::Ko, "log") => Some("로그"),
        (SpeechLocale::En, "log") => Some("log"),
        (SpeechLocale::Ko, "ln") => Some("자연로그"),
        (SpeechLocale::En, "ln") => Some("natural log"),
        (SpeechLocale::Ko, "exp") => Some("지수 함수"),
        (SpeechLocale::En, "exp") => Some("exponential"),
        (SpeechLocale::Ko, "lim" | "Lim") => Some("극한"),
        (SpeechLocale::En, "lim" | "Lim") => Some("limit"),
        (SpeechLocale::Ko, "det") => Some("행렬식"),
        (SpeechLocale::En, "det") => Some("determinant"),
        (SpeechLocale::Ko, "max") => Some("최댓값"),
        (SpeechLocale::En, "max") => Some("maximum"),
        (SpeechLocale::Ko, "min") => Some("최솟값"),
        (SpeechLocale::En, "min") => Some("minimum"),

        // Blackboard standard number sets
        (SpeechLocale::Ko, "ℝ") => Some("실수 집합"),
        (SpeechLocale::En, "ℝ") => Some("real numbers"),
        (SpeechLocale::Ko, "ℤ") => Some("정수 집합"),
        (SpeechLocale::En, "ℤ") => Some("integers"),
        (SpeechLocale::Ko, "ℕ") => Some("자연수 집합"),
        (SpeechLocale::En, "ℕ") => Some("natural numbers"),
        (SpeechLocale::Ko, "ℚ") => Some("유리수 집합"),
        (SpeechLocale::En, "ℚ") => Some("rational numbers"),
        (SpeechLocale::Ko, "ℂ") => Some("복소수 집합"),
        (SpeechLocale::En, "ℂ") => Some("complex numbers"),

        // Lowercase Greek letters
        (SpeechLocale::Ko, "α") => Some("알파"),
        (SpeechLocale::En, "α") => Some("alpha"),
        (SpeechLocale::Ko, "β") => Some("베타"),
        (SpeechLocale::En, "β") => Some("beta"),
        (SpeechLocale::Ko, "γ") => Some("감마"),
        (SpeechLocale::En, "γ") => Some("gamma"),
        (SpeechLocale::Ko, "δ") => Some("델타"),
        (SpeechLocale::En, "δ") => Some("delta"),
        (SpeechLocale::Ko, "ε") => Some("엡실론"),
        (SpeechLocale::En, "ε") => Some("epsilon"),
        (SpeechLocale::Ko, "ζ") => Some("제타"),
        (SpeechLocale::En, "ζ") => Some("zeta"),
        (SpeechLocale::Ko, "η") => Some("에타"),
        (SpeechLocale::En, "η") => Some("eta"),
        (SpeechLocale::Ko, "θ" | "ϑ") => Some("세타"),
        (SpeechLocale::En, "θ" | "ϑ") => Some("theta"),
        (SpeechLocale::Ko, "ι") => Some("이오타"),
        (SpeechLocale::En, "ι") => Some("iota"),
        (SpeechLocale::Ko, "κ") => Some("카파"),
        (SpeechLocale::En, "κ") => Some("kappa"),
        (SpeechLocale::Ko, "λ") => Some("람다"),
        (SpeechLocale::En, "λ") => Some("lambda"),
        (SpeechLocale::Ko, "μ") => Some("뮤"),
        (SpeechLocale::En, "μ") => Some("mu"),
        (SpeechLocale::Ko, "ν") => Some("뉴"),
        (SpeechLocale::En, "ν") => Some("nu"),
        (SpeechLocale::Ko, "ξ") => Some("크시"),
        (SpeechLocale::En, "ξ") => Some("xi"),
        (SpeechLocale::Ko, "ο") => Some("오미크론"),
        (SpeechLocale::En, "ο") => Some("omicron"),
        (SpeechLocale::Ko, "π" | "ϖ") => Some("파이"),
        (SpeechLocale::En, "π" | "ϖ") => Some("pi"),
        (SpeechLocale::Ko, "ρ" | "ϱ") => Some("로"),
        (SpeechLocale::En, "ρ" | "ϱ") => Some("rho"),
        (SpeechLocale::Ko, "σ" | "ς") => Some("시그마"),
        (SpeechLocale::En, "σ" | "ς") => Some("sigma"),
        (SpeechLocale::Ko, "τ") => Some("타우"),
        (SpeechLocale::En, "τ") => Some("tau"),
        (SpeechLocale::Ko, "υ") => Some("입실론"),
        (SpeechLocale::En, "υ") => Some("upsilon"),
        (SpeechLocale::Ko, "φ") => Some("파이"),
        (SpeechLocale::En, "φ") => Some("phi"),
        (SpeechLocale::Ko, "χ") => Some("카이"),
        (SpeechLocale::En, "χ") => Some("chi"),
        (SpeechLocale::Ko, "ψ") => Some("프사이"),
        (SpeechLocale::En, "ψ") => Some("psi"),
        (SpeechLocale::Ko, "ω") => Some("오메가"),
        (SpeechLocale::En, "ω") => Some("omega"),

        // Uppercase Greek letters
        (SpeechLocale::Ko, "Γ") => Some("대문자 감마"),
        (SpeechLocale::En, "Γ") => Some("capital gamma"),
        (SpeechLocale::Ko, "Δ") => Some("대문자 델타"),
        (SpeechLocale::En, "Δ") => Some("capital delta"),
        (SpeechLocale::Ko, "Θ") => Some("대문자 세타"),
        (SpeechLocale::En, "Θ") => Some("capital theta"),
        (SpeechLocale::Ko, "Λ") => Some("대문자 람다"),
        (SpeechLocale::En, "Λ") => Some("capital lambda"),
        (SpeechLocale::Ko, "Ξ") => Some("대문자 크시"),
        (SpeechLocale::En, "Ξ") => Some("capital xi"),
        (SpeechLocale::Ko, "Π") => Some("대문자 파이"),
        (SpeechLocale::En, "Π") => Some("capital pi"),
        (SpeechLocale::Ko, "Σ") => Some("대문자 시그마"),
        (SpeechLocale::En, "Σ") => Some("capital sigma"),
        (SpeechLocale::Ko, "Φ") => Some("대문자 파이"),
        (SpeechLocale::En, "Φ") => Some("capital phi"),
        (SpeechLocale::Ko, "Ψ") => Some("대문자 프사이"),
        (SpeechLocale::En, "Ψ") => Some("capital psi"),
        (SpeechLocale::Ko, "Ω") => Some("대문자 오메가"),
        (SpeechLocale::En, "Ω") => Some("capital omega"),

        // Punctuation & delimiters when appearing bare
        (SpeechLocale::Ko, "(") => Some("괄호 열고"),
        (SpeechLocale::En, "(") => Some("open parenthesis"),
        (SpeechLocale::Ko, ")") => Some("괄호 닫고"),
        (SpeechLocale::En, ")") => Some("close parenthesis"),
        (SpeechLocale::Ko, ",") => Some("쉼표"),
        (SpeechLocale::En, ",") => Some("comma"),
        _ => None,
    }
}

fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}
