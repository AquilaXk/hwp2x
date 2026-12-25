//! Tokenizer for Hancom Equation Script v6.0 with LaTeX compatibility aliases,
//! quoted literal strings, spacing shorthands, and Hancom PUA normalization.

use crate::renderer::equation::symbols::normalize_hancom_pua_char;

fn is_single_delim_char(c: char) -> bool {
    matches!(
        c,
        '{' | '}'
            | '^'
            | '_'
            | '#'
            | '&'
            | '('
            | ')'
            | '['
            | ']'
            | '|'
            | '='
            | '+'
            | '-'
            | ','
            | ';'
            | '~'
            | '`'
            | '\''
    )
}

/// Tokenize a Hancom Equation Script v6.0 string into lexical tokens.
///
/// Preserves quoted literal strings (`"..."`), LaTeX backslash commands (`\frac`, `\alpha`,
/// `\,`, `\;`, `\:`, `\!`, `\{`, `\}`, `\\`), spacing shorthands (`~`, `` ` ``), multi-char
/// math operators (`<->`, `<=>`, `+-`, `-+`, `!=`, `<=`, `>=`, `->`, `<-`, `=>`, `||`, `<<`,
/// `>>`, `...`, `'''`, `''`), and single delimiters while normalizing Hancom PUA math glyphs.
pub fn tokenize(script: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = script.chars().map(normalize_hancom_pua_char).collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }

        // Quoted literal string: `"..."`
        if c == '"' {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            tokens.push(chars[start..i].iter().collect());
            continue;
        }

        // LaTeX backslash commands (`\alpha`, `\frac`, `\\`, `\,`, `\;`, `\:`, `\!`, `\{`, `\}`)
        if c == '\\' {
            if i + 1 < chars.len() {
                let next = chars[i + 1];
                if next.is_ascii_alphabetic() {
                    let start = i;
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    tokens.push(chars[start..i].iter().collect());
                    continue;
                }
                // Two-char escaped symbol (`\\`, `\{`, `\}`, `\,`, `\;`, `\:`, `\!`, `\ `, `\|`)
                let two: String = [c, next].iter().collect();
                tokens.push(two);
                i += 2;
                continue;
            }
            tokens.push("\\".to_string());
            i += 1;
            continue;
        }

        // Three-character operators (`<->`, `<=>`, `...`, `'''`)
        if i + 2 < chars.len() {
            let three: String = [c, chars[i + 1], chars[i + 2]].iter().collect();
            if matches!(three.as_str(), "<->" | "<=>" | "..." | "'''") {
                tokens.push(three);
                i += 3;
                continue;
            }
        }

        // Two-character operators
        if i + 1 < chars.len() {
            let two: String = [c, chars[i + 1]].iter().collect();
            if matches!(
                two.as_str(),
                "+-" | "-+" | "!=" | "<=" | ">=" | "->" | "<-" | "=>" | "||" | "<<" | ">>" | "''"
            ) {
                tokens.push(two);
                i += 2;
                continue;
            }
        }

        if is_single_delim_char(c) {
            tokens.push(c.to_string());
            i += 1;
            continue;
        }

        let start = i;
        while i < chars.len()
            && !chars[i].is_whitespace()
            && !is_single_delim_char(chars[i])
            && chars[i] != '\\'
            && chars[i] != '"'
        {
            i += 1;
        }
        tokens.push(chars[start..i].iter().collect());
    }
    tokens
}
