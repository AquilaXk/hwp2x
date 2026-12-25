//! Complete Hancom Equation Script v6.0 symbol, Greek, operator, Roman function,
//! mathematical alphabet, and named color lookup tables.

use crate::renderer::equation::{EqDecoration, EqFontStyle};
use crate::units::ColorRef;

/// Normalize legacy Hancom Equation PUA glyphs to canonical Unicode math equivalents.
pub fn normalize_hancom_pua_char(c: char) -> char {
    match c {
        '\u{E000}' | '\u{F07C}' => '|',
        '\u{E001}' => '‖',
        '\u{E002}' => '⟨',
        '\u{E003}' => '⟩',
        '\u{E004}' => '⌊',
        '\u{E005}' => '⌋',
        '\u{E006}' => '⌈',
        '\u{E007}' => '⌉',
        '\u{F020}' => ' ',
        '\u{F02B}' => '+',
        '\u{F02D}' => '−',
        '\u{F03D}' => '=',
        '\u{F0B1}' => '±',
        '\u{F0B4}' => '×',
        '\u{F0B8}' => '÷',
        '\u{F0A3}' => '≤',
        '\u{F0B3}' => '≥',
        '\u{F0B9}' => '≠',
        '\u{F0BB}' => '≈',
        '\u{F0A5}' => '∞',
        '\u{F0D1}' => '∇',
        '\u{F0B6}' => '∂',
        '\u{F0E5}' => '∑',
        '\u{F0D5}' => '∏',
        '\u{F0F2}' => '∫',
        other => other,
    }
}

/// Normalize any Hancom Equation PUA characters inside a string.
pub fn normalize_hancom_pua(s: &str) -> String {
    if !s.chars().any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)) {
        return s.to_string();
    }
    s.chars().map(normalize_hancom_pua_char).collect()
}

/// Map Hancom Equation Script v6.0 keywords, Greek letters (uppercase, lowercase, and variants),
/// arrows, relations, set theory, logic, calculus, and miscellaneous symbols to Unicode glyphs.
pub fn lookup_math_symbol(token: &str) -> Option<&'static str> {
    let raw = token.strip_prefix('\\').unwrap_or(token);

    // Case-sensitive checks first (distinguishing uppercase vs lowercase Greek, double arrows, Re/Im, Lim).
    match raw {
        "Alpha" => return Some("Α"),
        "Beta" => return Some("Β"),
        "Gamma" => return Some("Γ"),
        "Delta" => return Some("Δ"),
        "Epsilon" => return Some("Ε"),
        "Zeta" => return Some("Ζ"),
        "Eta" => return Some("Η"),
        "Theta" => return Some("Θ"),
        "Iota" => return Some("Ι"),
        "Kappa" => return Some("Κ"),
        "Lambda" => return Some("Λ"),
        "Mu" => return Some("Μ"),
        "Nu" => return Some("Ν"),
        "Xi" => return Some("Ξ"),
        "Omicron" => return Some("Ο"),
        "Pi" => return Some("Π"),
        "Rho" => return Some("Ρ"),
        "Sigma" => return Some("Σ"),
        "Tau" => return Some("Τ"),
        "Upsilon" => return Some("Υ"),
        "Phi" => return Some("Φ"),
        "Chi" => return Some("Χ"),
        "Psi" => return Some("Ψ"),
        "Omega" => return Some("Ω"),
        "Rightarrow" => return Some("⇒"),
        "Leftarrow" => return Some("⇐"),
        "Leftrightarrow" => return Some("⇔"),
        "Uparrow" => return Some("⇑"),
        "Downarrow" => return Some("⇓"),
        "Updownarrow" => return Some("⇕"),
        "Longrightarrow" => return Some("⟹"),
        "Longleftarrow" => return Some("⟸"),
        "Longleftrightarrow" => return Some("⟺"),
        "Re" => return Some("ℜ"),
        "Im" => return Some("ℑ"),
        "Lim" => return Some("Lim"),
        _ => {}
    }

    match raw.to_ascii_lowercase().as_str() {
        // Greek lowercase + variants
        "alpha" => Some("α"),
        "beta" => Some("β"),
        "gamma" => Some("γ"),
        "delta" => Some("δ"),
        "epsilon" | "varepsilon" => Some("ε"),
        "zeta" => Some("ζ"),
        "eta" => Some("η"),
        "theta" => Some("θ"),
        "vartheta" => Some("ϑ"),
        "iota" => Some("ι"),
        "kappa" | "varkappa" => Some("κ"),
        "lambda" => Some("λ"),
        "mu" => Some("μ"),
        "nu" => Some("ν"),
        "xi" => Some("ξ"),
        "omicron" => Some("ο"),
        "pi" => Some("π"),
        "varpi" => Some("ϖ"),
        "rho" => Some("ρ"),
        "varrho" => Some("ϱ"),
        "sigma" => Some("σ"),
        "varsigma" => Some("ς"),
        "tau" => Some("τ"),
        "upsilon" => Some("υ"),
        "phi" | "varphi" => Some("φ"),
        "chi" => Some("χ"),
        "psi" => Some("ψ"),
        "omega" => Some("ω"),

        // Big operators & integrals
        "sum" => Some("∑"),
        "prod" | "smallprod" => Some("∏"),
        "coprod" => Some("∐"),
        "int" | "integral" | "smallint" => Some("∫"),
        "dint" | "iint" => Some("∬"),
        "tint" | "iiint" => Some("∭"),
        "oint" | "smalloint" => Some("∮"),
        "odint" | "oiint" => Some("∯"),
        "otint" | "oiiint" => Some("∰"),
        "bigcup" => Some("⋃"),
        "bigcap" => Some("⋂"),
        "bigsqcup" => Some("⨆"),
        "bigoplus" => Some("⨁"),
        "bigotimes" => Some("⨂"),
        "bigvee" => Some("⋁"),
        "bigwedge" => Some("⋀"),
        "lim" => Some("lim"),

        // Binary & arithmetic operators
        "+-" | "plusminus" | "pm" => Some("±"),
        "-+" | "minusplus" | "mp" => Some("∓"),
        "times" => Some("×"),
        "cdot" | "centerdot" => Some("·"),
        "div" => Some("÷"),
        "ast" => Some("∗"),
        "star" => Some("⋆"),
        "circ" => Some("∘"),
        "bullet" => Some("•"),
        "oplus" => Some("⊕"),
        "ominus" => Some("⊖"),
        "otimes" => Some("⊗"),
        "oslash" => Some("⊘"),
        "odot" => Some("⊙"),
        "dagger" => Some("†"),
        "ddagger" => Some("‡"),
        "amalg" => Some("⨿"),
        "wr" => Some("≀"),
        "setminus" | "smallsetminus" => Some("∖"),
        "diamond" => Some("◇"),
        "bigtriangleup" => Some("△"),
        "bigtriangledown" => Some("▽"),

        // Relational operators
        "!=" | "neq" | "ne" => Some("≠"),
        "<=" | "leq" | "le" => Some("≤"),
        ">=" | "geq" | "ge" => Some("≥"),
        "approx" => Some("≈"),
        "equiv" => Some("≡"),
        "sim" => Some("∼"),
        "simeq" => Some("≃"),
        "cong" => Some("≅"),
        "propto" => Some("∝"),
        "ll" | "<<" => Some("≪"),
        "gg" | ">>" => Some("≫"),
        "prec" => Some("≺"),
        "succ" => Some("≻"),
        "preceq" => Some("≼"),
        "succeq" => Some("≽"),
        "perp" | "bot" => Some("⊥"),
        "top" => Some("⊤"),
        "parallel" => Some("∥"),
        "mid" => Some("∣"),
        "nmid" => Some("∤"),
        "models" => Some("⊨"),
        "vdash" => Some("⊢"),
        "dashv" => Some("⊣"),
        "asymp" => Some("≍"),
        "doteq" => Some("≐"),
        "bowtie" => Some("⋈"),
        "smile" => Some("⌣"),
        "frown" => Some("⌢"),

        // Set theory & logic
        "forall" => Some("∀"),
        "exists" => Some("∃"),
        "nexists" => Some("∄"),
        "in" => Some("∈"),
        "notin" => Some("∉"),
        "ni" | "owns" => Some("∋"),
        "subset" => Some("⊂"),
        "supset" => Some("⊃"),
        "subseteq" => Some("⊆"),
        "supseteq" => Some("⊇"),
        "nsubseteq" => Some("⊈"),
        "nsupseteq" => Some("⊉"),
        "sqsubset" => Some("⊏"),
        "sqsupset" => Some("⊐"),
        "sqsubseteq" => Some("⊑"),
        "sqsupseteq" => Some("⊒"),
        "cup" | "union" => Some("∪"),
        "cap" | "inter" => Some("∩"),
        "sqcup" => Some("⊔"),
        "sqcap" => Some("⊓"),
        "emptyset" | "varnothing" => Some("∅"),
        "neg" | "lnot" => Some("¬"),
        "land" | "wedge" => Some("∧"),
        "lor" | "vee" => Some("∨"),
        "therefore" => Some("∴"),
        "because" => Some("∵"),

        // Arrows
        "->" | "rightarrow" | "rarrow" => Some("→"),
        "<-" | "leftarrow" | "larrow" => Some("←"),
        "<->" | "leftrightarrow" | "lrarrow" => Some("↔"),
        "=>" | "rightarrow2" | "implies" => Some("⇒"),
        "leftarrow2" => Some("⇐"),
        "<=>" | "leftrightarrow2" | "iff" => Some("⇔"),
        "uparrow" | "uarrow" => Some("↑"),
        "downarrow" | "darrow" => Some("↓"),
        "updownarrow" | "udarrow" => Some("↕"),
        "mapsto" => Some("↦"),
        "nearrow" => Some("↗"),
        "searrow" => Some("↘"),
        "swarrow" => Some("↙"),
        "nwarrow" => Some("↖"),
        "hookleftarrow" => Some("↩"),
        "hookrightarrow" => Some("↪"),
        "rightharpoonup" => Some("⇀"),
        "rightharpoondown" => Some("⇁"),
        "leftharpoonup" => Some("↼"),
        "leftharpoondown" => Some("↽"),
        "longrightarrow" => Some("⟶"),
        "longleftarrow" => Some("⟵"),
        "longleftrightarrow" => Some("⟷"),

        // Calculus, geometry & misc
        "inf" | "infty" => Some("∞"),
        "partial" => Some("∂"),
        "nabla" => Some("∇"),
        "aleph" => Some("ℵ"),
        "hbar" => Some("ℏ"),
        "ell" => Some("ℓ"),
        "wp" => Some("℘"),
        "angle" => Some("∠"),
        "measuredangle" => Some("∡"),
        "sphericalangle" => Some("∢"),
        "triangle" => Some("△"),
        "triangledown" => Some("▽"),
        "triangleleft" => Some("◁"),
        "triangleright" => Some("▷"),
        "square" => Some("□"),
        "lozenge" => Some("◊"),
        "degree" | "deg" => Some("°"),
        "prime" => Some("′"),
        "dprime" => Some("″"),
        "tprime" => Some("‴"),
        "cdots" => Some("⋯"),
        "ldots" | "dots" | "..." => Some("…"),
        "vdots" => Some("⋮"),
        "ddots" => Some("⋱"),
        "lbrace" => Some("{"),
        "rbrace" => Some("}"),
        "langle" => Some("⟨"),
        "rangle" => Some("⟩"),
        "lfloor" => Some("⌊"),
        "rfloor" => Some("⌋"),
        "lceil" => Some("⌈"),
        "rceil" => Some("⌉"),
        "vert" => Some("|"),
        "dvert" => Some("‖"),
        "flat" => Some("♭"),
        "natural" => Some("♮"),
        "sharp" => Some("♯"),
        "clubsuit" => Some("♣"),
        "diamondsuit" => Some("♢"),
        "heartsuit" => Some("♡"),
        "spadesuit" => Some("♠"),
        "checkmark" => Some("✓"),
        "angstrom" => Some("Å"),
        "celsius" => Some("℃"),
        "fahrenheit" => Some("℉"),
        _ => None,
    }
}

/// Negate a relational symbol when preceded by `NOT` (e.g. `NOT =` -> `≠`, `NOT in` -> `∉`).
pub fn lookup_negated_symbol(sym: &str) -> Option<&'static str> {
    match sym {
        "=" => Some("≠"),
        "<" => Some("≮"),
        ">" => Some("≯"),
        "≤" => Some("≰"),
        "≥" => Some("≱"),
        "∈" => Some("∉"),
        "∋" => Some("∌"),
        "⊂" => Some("⊄"),
        "⊃" => Some("⊅"),
        "⊆" => Some("⊈"),
        "⊇" => Some("⊉"),
        "≡" => Some("≢"),
        "≈" => Some("≉"),
        "∼" => Some("≁"),
        "≃" => Some("≄"),
        "≅" => Some("≇"),
        "∣" => Some("∤"),
        "∥" => Some("∦"),
        "∃" => Some("∄"),
        _ => None,
    }
}

/// Standard upright Roman function names (preserving exact canonical casing).
pub fn lookup_roman_function(token: &str) -> Option<&'static str> {
    let raw = token.strip_prefix('\\').unwrap_or(token);
    if raw == "Pr" {
        return Some("Pr");
    }
    if raw == "Lim" {
        return Some("Lim");
    }
    match raw.to_ascii_lowercase().as_str() {
        "sin" => Some("sin"),
        "cos" => Some("cos"),
        "tan" => Some("tan"),
        "cot" => Some("cot"),
        "sec" => Some("sec"),
        "csc" => Some("csc"),
        "arcsin" => Some("arcsin"),
        "arccos" => Some("arccos"),
        "arctan" => Some("arctan"),
        "sinh" => Some("sinh"),
        "cosh" => Some("cosh"),
        "tanh" => Some("tanh"),
        "coth" => Some("coth"),
        "log" => Some("log"),
        "ln" => Some("ln"),
        "lg" => Some("lg"),
        "exp" => Some("exp"),
        "det" => Some("det"),
        "dim" => Some("dim"),
        "gcd" => Some("gcd"),
        "lcm" => Some("lcm"),
        "hom" => Some("hom"),
        "ker" => Some("ker"),
        "arg" => Some("arg"),
        "max" => Some("max"),
        "min" => Some("min"),
        "sup" => Some("sup"),
        "mod" => Some("mod"),
        "lim" => Some("lim"),
        "limsup" => Some("lim sup"),
        "liminf" => Some("lim inf"),
        _ => None,
    }
}

/// Returns `true` if the token is a Hancom/LaTeX integral operator.
pub fn is_integral_keyword(tok: &str) -> bool {
    let raw = tok.strip_prefix('\\').unwrap_or(tok);
    matches!(
        raw.to_ascii_uppercase().as_str(),
        "INT"
            | "INTEGRAL"
            | "SMALLINT"
            | "DINT"
            | "IINT"
            | "TINT"
            | "IIINT"
            | "OINT"
            | "SMALLOINT"
            | "ODINT"
            | "OIINT"
            | "OTINT"
            | "OIIINT"
    )
}

/// Returns `true` if the token is a big display operator whose scripts normally stack above/below.
pub fn is_big_limit_keyword(tok: &str) -> bool {
    let raw = tok.strip_prefix('\\').unwrap_or(tok);
    matches!(
        raw.to_ascii_uppercase().as_str(),
        "SUM"
            | "PROD"
            | "SMALLPROD"
            | "COPROD"
            | "BIGCUP"
            | "BIGCAP"
            | "BIGSQCUP"
            | "BIGOPLUS"
            | "BIGOTIMES"
            | "BIGVEE"
            | "BIGWEDGE"
            | "UNION"
            | "INTER"
            | "LIM"
            | "LIMSUP"
            | "LIMINF"
            | "MAX"
            | "MIN"
            | "SUP"
    )
}

/// Returns `true` if a rendered symbol string is an integral glyph.
pub fn is_integral_glyph(s: &str) -> bool {
    matches!(s, "∫" | "∬" | "∭" | "∮" | "∯" | "∰")
}

/// Returns `true` if a rendered symbol string is a stacked-limit big operator.
pub fn is_stacked_limit_glyph(s: &str) -> bool {
    matches!(
        s,
        "∑" | "∏"
            | "∐"
            | "⋃"
            | "⋂"
            | "⨆"
            | "⨁"
            | "⨂"
            | "⋁"
            | "⋀"
            | "∪"
            | "∩"
            | "lim"
            | "Lim"
            | "lim sup"
            | "lim inf"
            | "max"
            | "min"
            | "sup"
    )
}

/// Map Hancom/LaTeX decoration keywords to `EqDecoration` (all 16+ decorations).
pub fn lookup_decoration(tok: &str) -> Option<EqDecoration> {
    let raw = tok.strip_prefix('\\').unwrap_or(tok);
    match raw.to_ascii_uppercase().as_str() {
        "HAT" | "WIDEHAT" => Some(EqDecoration::Hat),
        "BAR" => Some(EqDecoration::Bar),
        "VEC" => Some(EqDecoration::Vec),
        "TILDE" | "WIDETILDE" => Some(EqDecoration::Tilde),
        "DOT" => Some(EqDecoration::Dot),
        "DDOT" => Some(EqDecoration::Ddot),
        "UNDER" => Some(EqDecoration::Under),
        "UNDERLINE" => Some(EqDecoration::Underline),
        "OVERLINE" => Some(EqDecoration::Overline),
        "BOX" | "BOXED" => Some(EqDecoration::Box),
        "CHECK" => Some(EqDecoration::Check),
        "ACUTE" => Some(EqDecoration::Acute),
        "GRAVE" => Some(EqDecoration::Grave),
        "BREVE" => Some(EqDecoration::Breve),
        "ARCH" => Some(EqDecoration::Arch),
        "DYAD" => Some(EqDecoration::Dyad),
        "CANCEL" | "STRIKE" | "STRIKETHROUGH" => Some(EqDecoration::Cancel),
        "PRIME" => Some(EqDecoration::Prime),
        "DPRIME" => Some(EqDecoration::Dprime),
        "TPRIME" => Some(EqDecoration::Tprime),
        _ => None,
    }
}

/// Map all 8 Hancom/LaTeX font styling keywords to `EqFontStyle`.
pub fn lookup_font_style(tok: &str) -> Option<EqFontStyle> {
    let raw = tok.strip_prefix('\\').unwrap_or(tok);
    match raw.to_ascii_uppercase().as_str() {
        "BOLD" | "BF" | "MATHBF" => Some(EqFontStyle::Bold),
        "RM" | "MATHRM" => Some(EqFontStyle::Roman),
        "IT" | "MATHIT" => Some(EqFontStyle::Italic),
        "SF" | "MATHSF" => Some(EqFontStyle::SansSerif),
        "TT" | "MATHTT" => Some(EqFontStyle::Monospace),
        "SCR" | "CAL" | "MATHCAL" | "MATHSCR" => Some(EqFontStyle::Calligraphic),
        "FRAK" | "MATHFRAK" => Some(EqFontStyle::Fraktur),
        "BB" | "MATHBB" => Some(EqFontStyle::Blackboard),
        _ => None,
    }
}

/// Transform ASCII alphanumerics into Unicode Mathematical Alphanumeric Symbols for
/// `Blackboard` (`ℝℤℕℚℂ`), `Calligraphic` (`𝒜..𝒵`), and `Fraktur` (`𝔄..𝔷`).
pub fn apply_math_alphabet(text: &str, style: EqFontStyle) -> String {
    match style {
        EqFontStyle::Blackboard => text.chars().map(to_blackboard_char).collect(),
        EqFontStyle::Calligraphic => text.chars().map(to_calligraphic_char).collect(),
        EqFontStyle::Fraktur => text.chars().map(to_fraktur_char).collect(),
        _ => text.to_string(),
    }
}

fn to_blackboard_char(c: char) -> char {
    match c {
        'C' => 'ℂ',
        'H' => 'ℍ',
        'N' => 'ℕ',
        'P' => 'ℙ',
        'Q' => 'ℚ',
        'R' => 'ℝ',
        'Z' => 'ℤ',
        'A'..='Z' => char::from_u32(0x1D538 + (c as u32 - 'A' as u32)).unwrap_or(c),
        'a'..='z' => char::from_u32(0x1D552 + (c as u32 - 'a' as u32)).unwrap_or(c),
        '0'..='9' => char::from_u32(0x1D7D8 + (c as u32 - '0' as u32)).unwrap_or(c),
        _ => c,
    }
}

fn to_calligraphic_char(c: char) -> char {
    match c {
        'B' => 'ℬ',
        'E' => 'ℰ',
        'F' => 'ℱ',
        'H' => 'ℋ',
        'I' => 'ℐ',
        'L' => 'ℒ',
        'M' => 'ℳ',
        'R' => 'ℛ',
        'A'..='Z' => char::from_u32(0x1D49C + (c as u32 - 'A' as u32)).unwrap_or(c),
        'e' => 'ℯ',
        'g' => 'ℊ',
        'o' => 'ℴ',
        'a'..='z' => char::from_u32(0x1D4B6 + (c as u32 - 'a' as u32)).unwrap_or(c),
        _ => c,
    }
}

fn to_fraktur_char(c: char) -> char {
    match c {
        'C' => 'ℭ',
        'H' => 'ℌ',
        'I' => 'ℑ',
        'R' => 'ℜ',
        'Z' => 'ℨ',
        'A'..='Z' => char::from_u32(0x1D504 + (c as u32 - 'A' as u32)).unwrap_or(c),
        'a'..='z' => char::from_u32(0x1D51E + (c as u32 - 'a' as u32)).unwrap_or(c),
        _ => c,
    }
}

/// Parse a `COLOR{...}` specification: named colors (`RED`, `BLUE`, ...), `#RRGGBB`,
/// or comma-separated RGB triples (`255,0,128`).
pub fn parse_eq_color(spec: &str) -> Option<ColorRef> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if (trimmed.starts_with('#')
        || (trimmed.len() == 6 && trimmed.chars().all(|c| c.is_ascii_hexdigit())))
        && let Some(c) = ColorRef::from_hex(trimmed)
    {
        return Some(c);
    }
    if trimmed.contains(',') {
        let parts: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        if parts.len() == 3
            && let (Ok(r), Ok(g), Ok(b)) = (
                parts[0].parse::<u8>(),
                parts[1].parse::<u8>(),
                parts[2].parse::<u8>(),
            )
        {
            return Some(ColorRef::rgb(r, g, b));
        }
    }
    match trimmed.to_ascii_uppercase().as_str() {
        "BLACK" => Some(ColorRef::BLACK),
        "WHITE" => Some(ColorRef::WHITE),
        "RED" => Some(ColorRef::rgb(220, 38, 38)),
        "GREEN" => Some(ColorRef::rgb(22, 163, 74)),
        "BLUE" => Some(ColorRef::rgb(37, 99, 235)),
        "YELLOW" => Some(ColorRef::rgb(234, 179, 8)),
        "CYAN" | "AQUA" => Some(ColorRef::rgb(6, 182, 212)),
        "MAGENTA" | "FUCHSIA" => Some(ColorRef::rgb(217, 70, 239)),
        "ORANGE" => Some(ColorRef::rgb(249, 115, 22)),
        "PURPLE" | "VIOLET" => Some(ColorRef::rgb(147, 51, 234)),
        "GRAY" | "GREY" => Some(ColorRef::rgb(107, 114, 128)),
        "SILVER" => Some(ColorRef::rgb(192, 192, 192)),
        "BROWN" => Some(ColorRef::rgb(146, 64, 14)),
        "PINK" => Some(ColorRef::rgb(236, 72, 153)),
        "NAVY" => Some(ColorRef::rgb(30, 58, 138)),
        "TEAL" => Some(ColorRef::rgb(13, 148, 136)),
        "MAROON" => Some(ColorRef::rgb(127, 29, 29)),
        "OLIVE" => Some(ColorRef::rgb(101, 163, 13)),
        _ => None,
    }
}
