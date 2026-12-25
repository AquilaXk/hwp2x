//! UTF-8 lexer for `HwpScript` with exact [`Span`] tracking and nested `${...}`
//! string interpolation.
//!
//! 100% pure Rust & WASM-safe.

use crate::document_core::scripting::{ScriptError, ScriptResult, Span};
use serde::{Deserialize, Serialize};

/// Lexical token kind emitted by [`Lexer`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum TokenKind {
    // Literals
    Int(i64),
    Float(f64),
    String(String),
    /// Opening segment of an interpolated string before `${` (e.g. `"Hello, `).
    InterpStart(String),
    /// Middle segment between `}` and the next `${`.
    InterpMid(String),
    /// Closing segment between `}` and the closing `"`.
    InterpEnd(String),

    // Identifiers & keywords
    Ident(String),
    Let,
    Fn,
    If,
    Else,
    While,
    For,
    In,
    Return,
    Break,
    Continue,
    True,
    False,
    Null,

    // Operators
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Assign,
    PlusAssign,
    MinusAssign,
    StarAssign,
    SlashAssign,
    PercentAssign,
    EqEq,
    BangEq,
    Lt,
    LtEq,
    Gt,
    GtEq,
    AndAnd,
    OrOr,
    Bang,

    // Delimiters
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Colon,
    Semicolon,
    Dot,

    Eof,
}

/// A lexed token carrying its kind, source [`Span`], and whether a newline preceded it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
    /// `true` if one or more line breaks appeared in trivia immediately before this token.
    pub newline_before: bool,
}

/// Tokenizes `HwpScript` source text into a vector of [`Token`]s terminated by [`TokenKind::Eof`].
pub fn tokenize(source: &str) -> ScriptResult<Vec<Token>> {
    Lexer::new(source).tokenize_all()
}

/// Stateful UTF-8 scanner supporting comments, Unicode identifiers, numeric literals,
/// raw single-quoted strings, and arbitrarily nested `${...}` interpolated double-quoted strings.
pub struct Lexer<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    /// Stack of active `${...}` interpolation brace nesting depths.
    /// Each entry counts `{` encountered inside that interpolation expression.
    interp_brace_depths: Vec<usize>,
    /// Tracks whether a newline was skipped before the next token.
    saw_newline: bool,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
            interp_brace_depths: Vec::new(),
            saw_newline: false,
        }
    }

    /// Consumes the entire input and returns all tokens ending with [`TokenKind::Eof`].
    pub fn tokenize_all(mut self) -> ScriptResult<Vec<Token>> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token()?;
            let is_eof = tok.kind == TokenKind::Eof;
            tokens.push(tok);
            if is_eof {
                break;
            }
        }
        Ok(tokens)
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_second_char(&self) -> Option<char> {
        let mut it = self.src[self.pos..].chars();
        it.next()?;
        it.next()
    }

    fn bump_char(&mut self) -> Option<char> {
        let ch = self.peek_char()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_whitespace_and_comments(&mut self) -> ScriptResult<()> {
        self.saw_newline = false;
        loop {
            match self.peek_char() {
                Some(' ' | '\t' | '\r') => {
                    self.bump_char();
                }
                Some('\n') => {
                    self.saw_newline = true;
                    self.bump_char();
                }
                Some('/') if self.peek_second_char() == Some('/') => {
                    self.bump_char();
                    self.bump_char();
                    while let Some(c) = self.peek_char() {
                        if c == '\n' {
                            break;
                        }
                        self.bump_char();
                    }
                }
                Some('/') if self.peek_second_char() == Some('*') => {
                    let start_pos = self.pos;
                    let start_line = self.line;
                    let start_col = self.col;
                    self.bump_char();
                    self.bump_char();
                    let mut depth = 1usize;
                    while depth > 0 {
                        match self.peek_char() {
                            None => {
                                return Err(ScriptError::Syntax {
                                    message: "Unterminated block comment".to_string(),
                                    span: Span::new(start_pos, 2, start_line, start_col),
                                });
                            }
                            Some('/') if self.peek_second_char() == Some('*') => {
                                self.bump_char();
                                self.bump_char();
                                depth += 1;
                            }
                            Some('*') if self.peek_second_char() == Some('/') => {
                                self.bump_char();
                                self.bump_char();
                                depth -= 1;
                            }
                            Some('\n') => {
                                self.saw_newline = true;
                                self.bump_char();
                            }
                            Some(_) => {
                                self.bump_char();
                            }
                        }
                    }
                }
                _ => break,
            }
        }
        Ok(())
    }

    fn next_token(&mut self) -> ScriptResult<Token> {
        self.skip_whitespace_and_comments()?;
        let newline_before = self.saw_newline;
        let start_pos = self.pos;
        let start_line = self.line;
        let start_col = self.col;

        let Some(ch) = self.peek_char() else {
            return Ok(Token {
                kind: TokenKind::Eof,
                span: Span::new(start_pos, 0, start_line, start_col),
                newline_before,
            });
        };

        // Handle closing `}` of an active `${...}` string interpolation.
        if ch == '}'
            && let Some(depth) = self.interp_brace_depths.last_mut()
        {
            if *depth == 0 {
                self.interp_brace_depths.pop();
                self.bump_char(); // consume `}`
                return self.scan_double_string_continuation(
                    start_pos,
                    start_line,
                    start_col,
                    newline_before,
                );
            } else {
                *depth -= 1;
                self.bump_char();
                return Ok(Token {
                    kind: TokenKind::RBrace,
                    span: Span::new(start_pos, 1, start_line, start_col),
                    newline_before,
                });
            }
        }

        // Track nested `{` inside an active `${...}` interpolation.
        if ch == '{'
            && let Some(depth) = self.interp_brace_depths.last_mut()
        {
            *depth += 1;
            self.bump_char();
            return Ok(Token {
                kind: TokenKind::LBrace,
                span: Span::new(start_pos, 1, start_line, start_col),
                newline_before,
            });
        }

        if ch == '"' {
            self.bump_char();
            return self.scan_double_string(start_pos, start_line, start_col, newline_before);
        }

        if ch == '\'' {
            self.bump_char();
            return self.scan_single_string(start_pos, start_line, start_col, newline_before);
        }

        if ch.is_ascii_digit() {
            return self.scan_number(start_pos, start_line, start_col, newline_before);
        }

        if is_ident_start(ch) {
            return Ok(self.scan_ident_or_keyword(
                start_pos,
                start_line,
                start_col,
                newline_before,
            ));
        }

        // Operators and delimiters
        self.bump_char();
        let kind = match ch {
            '+' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::PlusAssign
                } else {
                    TokenKind::Plus
                }
            }
            '-' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::MinusAssign
                } else {
                    TokenKind::Minus
                }
            }
            '*' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::StarAssign
                } else {
                    TokenKind::Star
                }
            }
            '/' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::SlashAssign
                } else {
                    TokenKind::Slash
                }
            }
            '%' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::PercentAssign
                } else {
                    TokenKind::Percent
                }
            }
            '=' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::EqEq
                } else {
                    TokenKind::Assign
                }
            }
            '!' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            '<' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::LtEq
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                if self.peek_char() == Some('=') {
                    self.bump_char();
                    TokenKind::GtEq
                } else {
                    TokenKind::Gt
                }
            }
            '&' => {
                if self.peek_char() == Some('&') {
                    self.bump_char();
                    TokenKind::AndAnd
                } else {
                    return Err(ScriptError::Syntax {
                        message: "Unexpected '&'; did you mean '&&'?".to_string(),
                        span: Span::new(start_pos, 1, start_line, start_col),
                    });
                }
            }
            '|' => {
                if self.peek_char() == Some('|') {
                    self.bump_char();
                    TokenKind::OrOr
                } else {
                    return Err(ScriptError::Syntax {
                        message: "Unexpected '|'; did you mean '||'?".to_string(),
                        span: Span::new(start_pos, 1, start_line, start_col),
                    });
                }
            }
            '(' => TokenKind::LParen,
            ')' => TokenKind::RParen,
            '[' => TokenKind::LBracket,
            ']' => TokenKind::RBracket,
            '{' => TokenKind::LBrace,
            '}' => TokenKind::RBrace,
            ',' => TokenKind::Comma,
            ':' => TokenKind::Colon,
            ';' => TokenKind::Semicolon,
            '.' => TokenKind::Dot,
            other => {
                return Err(ScriptError::Syntax {
                    message: format!("Unexpected character '{other}'"),
                    span: Span::new(start_pos, other.len_utf8(), start_line, start_col),
                });
            }
        };

        Ok(Token {
            kind,
            span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
            newline_before,
        })
    }

    fn scan_double_string(
        &mut self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
        newline_before: bool,
    ) -> ScriptResult<Token> {
        let mut buf = String::new();
        loop {
            match self.peek_char() {
                None => {
                    return Err(ScriptError::Syntax {
                        message: "Unterminated string literal".to_string(),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                    });
                }
                Some('"') => {
                    self.bump_char();
                    return Ok(Token {
                        kind: TokenKind::String(buf),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                        newline_before,
                    });
                }
                Some('$') if self.peek_second_char() == Some('{') => {
                    self.bump_char();
                    self.bump_char();
                    self.interp_brace_depths.push(0);
                    return Ok(Token {
                        kind: TokenKind::InterpStart(buf),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                        newline_before,
                    });
                }
                Some('\\') => {
                    let esc = self.scan_escape()?;
                    buf.push(esc);
                }
                Some(c) => {
                    self.bump_char();
                    buf.push(c);
                }
            }
        }
    }

    fn scan_double_string_continuation(
        &mut self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
        newline_before: bool,
    ) -> ScriptResult<Token> {
        let mut buf = String::new();
        loop {
            match self.peek_char() {
                None => {
                    return Err(ScriptError::Syntax {
                        message: "Unterminated interpolated string literal".to_string(),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                    });
                }
                Some('"') => {
                    self.bump_char();
                    return Ok(Token {
                        kind: TokenKind::InterpEnd(buf),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                        newline_before,
                    });
                }
                Some('$') if self.peek_second_char() == Some('{') => {
                    self.bump_char();
                    self.bump_char();
                    self.interp_brace_depths.push(0);
                    return Ok(Token {
                        kind: TokenKind::InterpMid(buf),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                        newline_before,
                    });
                }
                Some('\\') => {
                    let esc = self.scan_escape()?;
                    buf.push(esc);
                }
                Some(c) => {
                    self.bump_char();
                    buf.push(c);
                }
            }
        }
    }

    fn scan_single_string(
        &mut self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
        newline_before: bool,
    ) -> ScriptResult<Token> {
        let mut buf = String::new();
        loop {
            match self.peek_char() {
                None => {
                    return Err(ScriptError::Syntax {
                        message: "Unterminated single-quoted string literal".to_string(),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                    });
                }
                Some('\'') => {
                    self.bump_char();
                    return Ok(Token {
                        kind: TokenKind::String(buf),
                        span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                        newline_before,
                    });
                }
                Some('\\') => {
                    self.bump_char();
                    match self.peek_char() {
                        Some('\'') => {
                            self.bump_char();
                            buf.push('\'');
                        }
                        Some('\\') => {
                            self.bump_char();
                            buf.push('\\');
                        }
                        Some(other) => {
                            // Preserve backslashes in single-quoted strings (great for regexes).
                            buf.push('\\');
                            buf.push(other);
                            self.bump_char();
                        }
                        None => {
                            return Err(ScriptError::Syntax {
                                message: "Unterminated single-quoted string literal".to_string(),
                                span: Span::new(
                                    start_pos,
                                    self.pos - start_pos,
                                    start_line,
                                    start_col,
                                ),
                            });
                        }
                    }
                }
                Some(c) => {
                    self.bump_char();
                    buf.push(c);
                }
            }
        }
    }

    fn scan_escape(&mut self) -> ScriptResult<char> {
        let esc_pos = self.pos;
        let esc_line = self.line;
        let esc_col = self.col;
        self.bump_char(); // consume `\`
        let Some(c) = self.bump_char() else {
            return Err(ScriptError::Syntax {
                message: "Unterminated escape sequence".to_string(),
                span: Span::new(esc_pos, 1, esc_line, esc_col),
            });
        };
        match c {
            '"' => Ok('"'),
            '\'' => Ok('\''),
            '\\' => Ok('\\'),
            '$' => Ok('$'),
            'n' => Ok('\n'),
            'r' => Ok('\r'),
            't' => Ok('\t'),
            '0' => Ok('\0'),
            'u' => {
                if self.bump_char() != Some('{') {
                    return Err(ScriptError::Syntax {
                        message: "Expected '{' after '\\u' escape".to_string(),
                        span: Span::new(esc_pos, self.pos - esc_pos, esc_line, esc_col),
                    });
                }
                let mut hex = String::new();
                while let Some(h) = self.peek_char() {
                    if h == '}' {
                        self.bump_char();
                        break;
                    }
                    if !h.is_ascii_hexdigit() || hex.len() >= 6 {
                        return Err(ScriptError::Syntax {
                            message: "Invalid Unicode escape sequence".to_string(),
                            span: Span::new(esc_pos, self.pos - esc_pos, esc_line, esc_col),
                        });
                    }
                    hex.push(h);
                    self.bump_char();
                }
                let code = u32::from_str_radix(&hex, 16).map_err(|_| ScriptError::Syntax {
                    message: "Invalid Unicode escape code point".to_string(),
                    span: Span::new(esc_pos, self.pos - esc_pos, esc_line, esc_col),
                })?;
                char::from_u32(code).ok_or_else(|| ScriptError::Syntax {
                    message: format!("Invalid Unicode scalar value U+{code:04X}"),
                    span: Span::new(esc_pos, self.pos - esc_pos, esc_line, esc_col),
                })
            }
            other => Err(ScriptError::Syntax {
                message: format!("Unknown escape sequence '\\{other}'"),
                span: Span::new(esc_pos, self.pos - esc_pos, esc_line, esc_col),
            }),
        }
    }

    fn scan_number(
        &mut self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
        newline_before: bool,
    ) -> ScriptResult<Token> {
        // Hex `0x...` or binary `0b...` integer literals.
        if self.peek_char() == Some('0') {
            if matches!(self.peek_second_char(), Some('x' | 'X')) {
                self.bump_char();
                self.bump_char();
                let mut digits = String::new();
                while let Some(c) = self.peek_char() {
                    if c.is_ascii_hexdigit() {
                        digits.push(c);
                        self.bump_char();
                    } else if c == '_' {
                        self.bump_char();
                    } else {
                        break;
                    }
                }
                let span = Span::new(start_pos, self.pos - start_pos, start_line, start_col);
                let val = i64::from_str_radix(&digits, 16).map_err(|_| ScriptError::Syntax {
                    message: "Invalid hexadecimal integer literal".to_string(),
                    span,
                })?;
                return Ok(Token {
                    kind: TokenKind::Int(val),
                    span,
                    newline_before,
                });
            }
            if matches!(self.peek_second_char(), Some('b' | 'B')) {
                self.bump_char();
                self.bump_char();
                let mut digits = String::new();
                while let Some(c) = self.peek_char() {
                    if c == '0' || c == '1' {
                        digits.push(c);
                        self.bump_char();
                    } else if c == '_' {
                        self.bump_char();
                    } else {
                        break;
                    }
                }
                let span = Span::new(start_pos, self.pos - start_pos, start_line, start_col);
                let val = i64::from_str_radix(&digits, 2).map_err(|_| ScriptError::Syntax {
                    message: "Invalid binary integer literal".to_string(),
                    span,
                })?;
                return Ok(Token {
                    kind: TokenKind::Int(val),
                    span,
                    newline_before,
                });
            }
        }

        let mut buf = String::new();
        let mut is_float = false;

        while let Some(c) = self.peek_char() {
            if c.is_ascii_digit() {
                buf.push(c);
                self.bump_char();
            } else if c == '_' {
                self.bump_char();
            } else {
                break;
            }
        }

        // Fractional part `.digits` (only if followed by a digit so `1.foo` isn't misread).
        if self.peek_char() == Some('.')
            && self.peek_second_char().is_some_and(|c| c.is_ascii_digit())
        {
            is_float = true;
            buf.push('.');
            self.bump_char();
            while let Some(c) = self.peek_char() {
                if c.is_ascii_digit() {
                    buf.push(c);
                    self.bump_char();
                } else if c == '_' {
                    self.bump_char();
                } else {
                    break;
                }
            }
        }

        // Scientific notation exponent `e[+-]?digits`
        if matches!(self.peek_char(), Some('e' | 'E')) {
            is_float = true;
            buf.push('e');
            self.bump_char();
            if matches!(self.peek_char(), Some('+' | '-'))
                && let Some(sign) = self.bump_char()
            {
                buf.push(sign);
            }
            let mut exp_digits = 0usize;
            while let Some(c) = self.peek_char() {
                if c.is_ascii_digit() {
                    buf.push(c);
                    exp_digits += 1;
                    self.bump_char();
                } else if c == '_' {
                    self.bump_char();
                } else {
                    break;
                }
            }
            if exp_digits == 0 {
                return Err(ScriptError::Syntax {
                    message: "Expected exponent digits in floating-point literal".to_string(),
                    span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
                });
            }
        }

        let span = Span::new(start_pos, self.pos - start_pos, start_line, start_col);
        if is_float {
            let val = buf.parse::<f64>().map_err(|_| ScriptError::Syntax {
                message: format!("Invalid floating-point literal '{buf}'"),
                span,
            })?;
            Ok(Token {
                kind: TokenKind::Float(val),
                span,
                newline_before,
            })
        } else {
            let val = buf.parse::<i64>().map_err(|_| ScriptError::Syntax {
                message: format!("Integer literal '{buf}' out of 64-bit signed range"),
                span,
            })?;
            Ok(Token {
                kind: TokenKind::Int(val),
                span,
                newline_before,
            })
        }
    }

    fn scan_ident_or_keyword(
        &mut self,
        start_pos: usize,
        start_line: usize,
        start_col: usize,
        newline_before: bool,
    ) -> Token {
        while let Some(c) = self.peek_char() {
            if is_ident_continue(c) {
                self.bump_char();
            } else {
                break;
            }
        }
        let lexeme = &self.src[start_pos..self.pos];
        let kind = match lexeme {
            "let" => TokenKind::Let,
            "fn" => TokenKind::Fn,
            "if" => TokenKind::If,
            "else" => TokenKind::Else,
            "while" => TokenKind::While,
            "for" => TokenKind::For,
            "in" => TokenKind::In,
            "return" => TokenKind::Return,
            "break" => TokenKind::Break,
            "continue" => TokenKind::Continue,
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            "null" => TokenKind::Null,
            _ => TokenKind::Ident(lexeme.to_string()),
        };
        let _ = self.bytes; // keep slice reference alive without dead_code warnings
        Token {
            kind,
            span: Span::new(start_pos, self.pos - start_pos, start_line, start_col),
            newline_before,
        }
    }
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}
