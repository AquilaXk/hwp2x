//! Abstract Syntax Tree and bounded recursive-descent / Pratt parser for `HwpScript`.
//!
//! Supports `let`, `fn` (named & anonymous closures), `if`/`else`, `while`, `for x in arr`,
//! `return`, `break`, `continue`, arithmetic/comparison/logical ops, compound assignments,
//! interpolated strings `"..."`, array literals `[...]`, map literals `{k: v}`, indexing
//! `a[i]` / property access `m.k`, and arbitrary call chains `f(x)(y)`.

use crate::document_core::scripting::lexer::{Token, TokenKind, tokenize};
use crate::document_core::scripting::{ScriptError, ScriptResult, Span};
use serde::{Deserialize, Serialize};

/// Hard nesting limit preventing stack overflow on adversarially nested inputs (debug & WASM safe).
pub const MAX_PARSE_DEPTH: usize = 64;
/// Maximum parameter count for a function definition.
pub const MAX_PARAMS: usize = 64;
/// Maximum argument count for a function call.
pub const MAX_ARGS: usize = 64;

/// Top-level parsed `HwpScript` program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Program {
    pub stmts: Vec<Stmt>,
}

/// Statement AST node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Stmt {
    Let {
        name: String,
        init: Expr,
        span: Span,
    },
    FnDecl {
        name: String,
        params: Vec<String>,
        body: Vec<Stmt>,
        span: Span,
    },
    If {
        cond: Expr,
        then_branch: Vec<Stmt>,
        else_branch: Option<Vec<Stmt>>,
        span: Span,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    ForIn {
        var: String,
        iter: Expr,
        body: Vec<Stmt>,
        span: Span,
    },
    Return {
        value: Option<Expr>,
        span: Span,
    },
    Break {
        span: Span,
    },
    Continue {
        span: Span,
    },
    Block {
        stmts: Vec<Stmt>,
        span: Span,
    },
    ExprStmt {
        expr: Expr,
        has_semicolon: bool,
        span: Span,
    },
}

impl Stmt {
    pub fn span(&self) -> Span {
        match self {
            Self::Let { span, .. }
            | Self::FnDecl { span, .. }
            | Self::If { span, .. }
            | Self::While { span, .. }
            | Self::ForIn { span, .. }
            | Self::Return { span, .. }
            | Self::Break { span }
            | Self::Continue { span }
            | Self::Block { span, .. }
            | Self::ExprStmt { span, .. } => *span,
        }
    }
}

/// Segment inside an interpolated string literal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum InterpPart {
    Literal(String),
    Expr(Expr),
}

/// Unary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnaryOp {
    Neg,
    Pos,
    Not,
}

/// Binary operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

/// Assignment target (`ident` or `object[index]` / `object.prop`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AssignTarget {
    Ident(String),
    Index { object: Box<Expr>, index: Box<Expr> },
}

/// Expression AST node with source [`Span`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    pub fn new(kind: ExprKind, span: Span) -> Self {
        Self { kind, span }
    }
}

/// Expression kind variants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ExprKind {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    InterpolatedString(Vec<InterpPart>),
    Ident(String),
    Array(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Assign {
        target: AssignTarget,
        op: Option<BinaryOp>,
        value: Box<Expr>,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
    },
    FnExpr {
        params: Vec<String>,
        body: Vec<Stmt>,
    },
    IfExpr {
        cond: Box<Expr>,
        then_branch: Vec<Stmt>,
        else_branch: Option<Vec<Stmt>>,
    },
}

/// Lexes and parses `HwpScript` source text into a [`Program`] AST.
pub fn parse_program(source: &str) -> ScriptResult<Program> {
    let tokens = tokenize(source)?;
    Parser::new(tokens).parse_program()
}

/// Recursive-descent statement parser + precedence-climbing expression parser.
pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
    eof: Token,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        let eof = tokens.last().cloned().unwrap_or(Token {
            kind: TokenKind::Eof,
            span: Span::default(),
            newline_before: false,
        });
        Self {
            tokens,
            pos: 0,
            depth: 0,
            eof,
        }
    }

    pub fn parse_program(mut self) -> ScriptResult<Program> {
        let mut stmts = Vec::new();
        while !self.is_eof() {
            if self.check(&TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        Ok(Program { stmts })
    }

    fn enter_depth(&mut self, span: Span) -> ScriptResult<()> {
        self.depth += 1;
        if self.depth > MAX_PARSE_DEPTH {
            return Err(ScriptError::Syntax {
                message: format!(
                    "Expression/block nesting exceeds maximum depth {MAX_PARSE_DEPTH}"
                ),
                span,
            });
        }
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or(&self.eof)
    }

    fn peek_next(&self) -> &Token {
        self.tokens.get(self.pos + 1).unwrap_or(&self.eof)
    }

    fn is_eof(&self) -> bool {
        self.peek().kind == TokenKind::Eof
    }

    fn check(&self, kind: &TokenKind) -> bool {
        &self.peek().kind == kind
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if !self.is_eof() {
            self.pos += 1;
        }
        tok
    }

    fn expect_token(&mut self, expected: &TokenKind, label: &str) -> ScriptResult<Token> {
        if self.check(expected) {
            Ok(self.advance())
        } else {
            let tok = self.peek();
            Err(ScriptError::Syntax {
                message: format!("Expected {label}, found {:?}", tok.kind),
                span: tok.span,
            })
        }
    }

    fn expect_ident(&mut self, label: &str) -> ScriptResult<(String, Span)> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.advance();
                Ok((name, tok.span))
            }
            _ => Err(ScriptError::Syntax {
                message: format!("Expected {label}, found {:?}", tok.kind),
                span: tok.span,
            }),
        }
    }

    fn consume_optional_semicolon(&mut self) -> bool {
        if self.check(&TokenKind::Semicolon) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn parse_stmt(&mut self) -> ScriptResult<Stmt> {
        let start_span = self.peek().span;
        self.enter_depth(start_span)?;
        let res = self.parse_stmt_inner();
        self.leave_depth();
        res
    }

    fn parse_stmt_inner(&mut self) -> ScriptResult<Stmt> {
        match &self.peek().kind {
            TokenKind::Let => self.parse_let_stmt(),
            TokenKind::Fn if matches!(self.peek_next().kind, TokenKind::Ident(_)) => {
                self.parse_fn_decl()
            }
            TokenKind::If => self.parse_if_stmt(),
            TokenKind::While => self.parse_while_stmt(),
            TokenKind::For => self.parse_for_stmt(),
            TokenKind::Return => self.parse_return_stmt(),
            TokenKind::Break => {
                let tok = self.advance();
                self.consume_optional_semicolon();
                Ok(Stmt::Break { span: tok.span })
            }
            TokenKind::Continue => {
                let tok = self.advance();
                self.consume_optional_semicolon();
                Ok(Stmt::Continue { span: tok.span })
            }
            TokenKind::LBrace => {
                // Distinguish a block statement from a map literal expression:
                // Empty `{}` or `{"k": ...}` or `{ident: ...}` at statement position could be a
                // map expression (e.g. final return value `{ "ok": true }`).
                if self.looks_like_map_literal() {
                    let expr = self.parse_expr()?;
                    let span = expr.span;
                    let has_semicolon = self.consume_optional_semicolon();
                    Ok(Stmt::ExprStmt {
                        expr,
                        has_semicolon,
                        span,
                    })
                } else {
                    let (stmts, span) = self.parse_block()?;
                    Ok(Stmt::Block { stmts, span })
                }
            }
            _ => {
                let expr = self.parse_expr()?;
                let span = expr.span;
                let has_semicolon = self.consume_optional_semicolon();
                Ok(Stmt::ExprStmt {
                    expr,
                    has_semicolon,
                    span,
                })
            }
        }
    }

    /// Lookahead heuristic to distinguish `{ "k": v }` / `{ k: v }` / `{}` (when followed by `;`/EOF/`}`)
    /// from a statement block `{ let x = 1; ... }`.
    fn looks_like_map_literal(&self) -> bool {
        if !self.check(&TokenKind::LBrace) {
            return false;
        }
        let next = self.peek_next();
        match &next.kind {
            // `{ ident : ... }` or `{ "str" : ... }`
            TokenKind::Ident(_) | TokenKind::String(_) => self
                .tokens
                .get(self.pos + 2)
                .is_some_and(|t| t.kind == TokenKind::Colon),
            _ => false,
        }
    }

    fn parse_let_stmt(&mut self) -> ScriptResult<Stmt> {
        let kw = self.advance(); // `let`
        let (name, _) = self.expect_ident("variable name after 'let'")?;
        self.expect_token(&TokenKind::Assign, "'='")?;
        let init = self.parse_expr()?;
        let span = kw.span.merge(init.span);
        self.consume_optional_semicolon();
        Ok(Stmt::Let { name, init, span })
    }

    fn parse_fn_decl(&mut self) -> ScriptResult<Stmt> {
        let kw = self.advance(); // `fn`
        let (name, _) = self.expect_ident("function name after 'fn'")?;
        let params = self.parse_param_list()?;
        let (body, body_span) = self.parse_block()?;
        Ok(Stmt::FnDecl {
            name,
            params,
            body,
            span: kw.span.merge(body_span),
        })
    }

    fn parse_param_list(&mut self) -> ScriptResult<Vec<String>> {
        self.expect_token(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.is_eof() {
            let (name, span) = self.expect_ident("parameter name")?;
            if params.len() >= MAX_PARAMS {
                return Err(ScriptError::Syntax {
                    message: format!("Function parameter count exceeds maximum {MAX_PARAMS}"),
                    span,
                });
            }
            params.push(name);
            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        self.expect_token(&TokenKind::RParen, "')'")?;
        Ok(params)
    }

    fn parse_block(&mut self) -> ScriptResult<(Vec<Stmt>, Span)> {
        let open = self.expect_token(&TokenKind::LBrace, "'{'")?;
        let mut stmts = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            if self.check(&TokenKind::Semicolon) {
                self.advance();
                continue;
            }
            stmts.push(self.parse_stmt()?);
        }
        let close = self.expect_token(&TokenKind::RBrace, "'}'")?;
        Ok((stmts, open.span.merge(close.span)))
    }

    fn parse_if_stmt(&mut self) -> ScriptResult<Stmt> {
        let kw = self.advance(); // `if`
        let cond = self.parse_expr()?;
        let (then_branch, mut end_span) = self.parse_block()?;
        let else_branch = if self.check(&TokenKind::Else) {
            self.advance();
            if self.check(&TokenKind::If) {
                let nested = self.parse_if_stmt()?;
                end_span = nested.span();
                Some(vec![nested])
            } else {
                let (else_stmts, else_span) = self.parse_block()?;
                end_span = else_span;
                Some(else_stmts)
            }
        } else {
            None
        };
        Ok(Stmt::If {
            cond,
            then_branch,
            else_branch,
            span: kw.span.merge(end_span),
        })
    }

    fn parse_while_stmt(&mut self) -> ScriptResult<Stmt> {
        let kw = self.advance(); // `while`
        let cond = self.parse_expr()?;
        let (body, body_span) = self.parse_block()?;
        Ok(Stmt::While {
            cond,
            body,
            span: kw.span.merge(body_span),
        })
    }

    fn parse_for_stmt(&mut self) -> ScriptResult<Stmt> {
        let kw = self.advance(); // `for`
        let (var, _) = self.expect_ident("loop variable name after 'for'")?;
        self.expect_token(&TokenKind::In, "'in'")?;
        let iter = self.parse_expr()?;
        let (body, body_span) = self.parse_block()?;
        Ok(Stmt::ForIn {
            var,
            iter,
            body,
            span: kw.span.merge(body_span),
        })
    }

    fn parse_return_stmt(&mut self) -> ScriptResult<Stmt> {
        let kw = self.advance(); // `return`
        let value = if self.check(&TokenKind::Semicolon)
            || self.check(&TokenKind::RBrace)
            || self.is_eof()
            || self.peek().newline_before
        {
            None
        } else {
            Some(self.parse_expr()?)
        };
        let end_span = value.as_ref().map_or(kw.span, |v| v.span);
        self.consume_optional_semicolon();
        Ok(Stmt::Return {
            value,
            span: kw.span.merge(end_span),
        })
    }

    // -----------------------------------------------------------------------
    // Expressions (Precedence climbing)
    // -----------------------------------------------------------------------

    fn parse_expr(&mut self) -> ScriptResult<Expr> {
        let span = self.peek().span;
        self.enter_depth(span)?;
        let res = self.parse_assignment();
        self.leave_depth();
        res
    }

    fn parse_assignment(&mut self) -> ScriptResult<Expr> {
        let lhs = self.parse_binary(1)?;
        let compound_op = match self.peek().kind {
            TokenKind::Assign => Some(None),
            TokenKind::PlusAssign => Some(Some(BinaryOp::Add)),
            TokenKind::MinusAssign => Some(Some(BinaryOp::Sub)),
            TokenKind::StarAssign => Some(Some(BinaryOp::Mul)),
            TokenKind::SlashAssign => Some(Some(BinaryOp::Div)),
            TokenKind::PercentAssign => Some(Some(BinaryOp::Mod)),
            _ => None,
        };
        if let Some(op) = compound_op {
            let eq_tok = self.advance();
            let rhs = self.parse_expr()?;
            let target = match lhs.kind {
                ExprKind::Ident(name) => AssignTarget::Ident(name),
                ExprKind::Index { object, index } => AssignTarget::Index { object, index },
                _ => {
                    return Err(ScriptError::Syntax {
                        message: "Invalid assignment target".to_string(),
                        span: lhs.span.merge(eq_tok.span),
                    });
                }
            };
            let span = lhs.span.merge(rhs.span);
            return Ok(Expr::new(
                ExprKind::Assign {
                    target,
                    op,
                    value: Box::new(rhs),
                },
                span,
            ));
        }
        Ok(lhs)
    }

    fn binary_op_precedence(kind: &TokenKind) -> Option<(BinaryOp, u8)> {
        match kind {
            TokenKind::OrOr => Some((BinaryOp::Or, 1)),
            TokenKind::AndAnd => Some((BinaryOp::And, 2)),
            TokenKind::EqEq => Some((BinaryOp::Eq, 3)),
            TokenKind::BangEq => Some((BinaryOp::Ne, 3)),
            TokenKind::Lt => Some((BinaryOp::Lt, 4)),
            TokenKind::LtEq => Some((BinaryOp::Le, 4)),
            TokenKind::Gt => Some((BinaryOp::Gt, 4)),
            TokenKind::GtEq => Some((BinaryOp::Ge, 4)),
            TokenKind::Plus => Some((BinaryOp::Add, 5)),
            TokenKind::Minus => Some((BinaryOp::Sub, 5)),
            TokenKind::Star => Some((BinaryOp::Mul, 6)),
            TokenKind::Slash => Some((BinaryOp::Div, 6)),
            TokenKind::Percent => Some((BinaryOp::Mod, 6)),
            _ => None,
        }
    }

    fn parse_binary(&mut self, min_prec: u8) -> ScriptResult<Expr> {
        let mut lhs = self.parse_unary()?;
        while let Some((op, prec)) = Self::binary_op_precedence(&self.peek().kind) {
            if prec < min_prec {
                break;
            }
            self.advance();
            let rhs = self.parse_binary(prec + 1)?;
            let span = lhs.span.merge(rhs.span);
            lhs = Expr::new(
                ExprKind::Binary {
                    op,
                    left: Box::new(lhs),
                    right: Box::new(rhs),
                },
                span,
            );
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> ScriptResult<Expr> {
        let mut ops: Vec<(UnaryOp, Span)> = Vec::new();
        loop {
            let op = match self.peek().kind {
                TokenKind::Minus => Some(UnaryOp::Neg),
                TokenKind::Plus => Some(UnaryOp::Pos),
                TokenKind::Bang => Some(UnaryOp::Not),
                _ => None,
            };
            if let Some(op) = op {
                let tok = self.advance();
                if ops.len() >= MAX_PARSE_DEPTH {
                    return Err(ScriptError::Syntax {
                        message: format!(
                            "Expression/block nesting exceeds maximum depth {MAX_PARSE_DEPTH}"
                        ),
                        span: tok.span,
                    });
                }
                ops.push((op, tok.span));
            } else {
                break;
            }
        }
        let mut expr = self.parse_postfix()?;
        for (op, op_span) in ops.into_iter().rev() {
            let span = op_span.merge(expr.span);
            expr = Expr::new(
                ExprKind::Unary {
                    op,
                    expr: Box::new(expr),
                },
                span,
            );
        }
        Ok(expr)
    }

    fn parse_postfix(&mut self) -> ScriptResult<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            // Avoid treating a `(` or `[` on a brand new line after a complete statement as a call/index.
            if self.peek().newline_before
                && matches!(self.peek().kind, TokenKind::LParen | TokenKind::LBracket)
            {
                break;
            }
            match self.peek().kind {
                TokenKind::LParen => {
                    self.advance();
                    let mut args = Vec::new();
                    while !self.check(&TokenKind::RParen) && !self.is_eof() {
                        let arg = self.parse_expr()?;
                        if args.len() >= MAX_ARGS {
                            return Err(ScriptError::Syntax {
                                message: format!("Call argument count exceeds maximum {MAX_ARGS}"),
                                span: arg.span,
                            });
                        }
                        args.push(arg);
                        if self.check(&TokenKind::Comma) {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    let close = self.expect_token(&TokenKind::RParen, "')'")?;
                    let span = expr.span.merge(close.span);
                    expr = Expr::new(
                        ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    );
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = self.parse_expr()?;
                    let close = self.expect_token(&TokenKind::RBracket, "']'")?;
                    let span = expr.span.merge(close.span);
                    expr = Expr::new(
                        ExprKind::Index {
                            object: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    );
                }
                TokenKind::Dot => {
                    self.advance();
                    let (prop, prop_span) = self.expect_ident("property name after '.'")?;
                    let span = expr.span.merge(prop_span);
                    expr = Expr::new(
                        ExprKind::Index {
                            object: Box::new(expr),
                            index: Box::new(Expr::new(ExprKind::Str(prop), prop_span)),
                        },
                        span,
                    );
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> ScriptResult<Expr> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Null => {
                self.advance();
                Ok(Expr::new(ExprKind::Null, tok.span))
            }
            TokenKind::True => {
                self.advance();
                Ok(Expr::new(ExprKind::Bool(true), tok.span))
            }
            TokenKind::False => {
                self.advance();
                Ok(Expr::new(ExprKind::Bool(false), tok.span))
            }
            TokenKind::Int(n) => {
                self.advance();
                Ok(Expr::new(ExprKind::Int(n), tok.span))
            }
            TokenKind::Float(f) => {
                self.advance();
                Ok(Expr::new(ExprKind::Float(f), tok.span))
            }
            TokenKind::String(s) => {
                self.advance();
                Ok(Expr::new(ExprKind::Str(s), tok.span))
            }
            TokenKind::InterpStart(first) => self.parse_interpolated_string(first, tok.span),
            TokenKind::Ident(name) => {
                self.advance();
                Ok(Expr::new(ExprKind::Ident(name), tok.span))
            }
            TokenKind::LParen => {
                let open = self.advance();
                let inner = self.parse_expr()?;
                let close = self.expect_token(&TokenKind::RParen, "')'")?;
                Ok(Expr::new(inner.kind, open.span.merge(close.span)))
            }
            TokenKind::LBracket => self.parse_array_literal(),
            TokenKind::LBrace => self.parse_map_literal(),
            TokenKind::Fn => {
                let kw = self.advance();
                let params = self.parse_param_list()?;
                let (body, body_span) = self.parse_block()?;
                Ok(Expr::new(
                    ExprKind::FnExpr { params, body },
                    kw.span.merge(body_span),
                ))
            }
            TokenKind::If => self.parse_if_expr(),
            _ => Err(ScriptError::Syntax {
                message: format!("Expected expression, found {:?}", tok.kind),
                span: tok.span,
            }),
        }
    }

    fn parse_interpolated_string(
        &mut self,
        first_lit: String,
        start_span: Span,
    ) -> ScriptResult<Expr> {
        self.advance(); // consume InterpStart
        let mut parts = Vec::new();
        if !first_lit.is_empty() {
            parts.push(InterpPart::Literal(first_lit));
        }

        loop {
            let expr = self.parse_expr()?;
            parts.push(InterpPart::Expr(expr));

            let next = self.peek().clone();
            match next.kind {
                TokenKind::InterpMid(mid) => {
                    self.advance();
                    if !mid.is_empty() {
                        parts.push(InterpPart::Literal(mid));
                    }
                }
                TokenKind::InterpEnd(tail) => {
                    self.advance();
                    if !tail.is_empty() {
                        parts.push(InterpPart::Literal(tail));
                    }
                    return Ok(Expr::new(
                        ExprKind::InterpolatedString(parts),
                        start_span.merge(next.span),
                    ));
                }
                _ => {
                    return Err(ScriptError::Syntax {
                        message: "Expected '}' to close string interpolation expression"
                            .to_string(),
                        span: next.span,
                    });
                }
            }
        }
    }

    fn parse_array_literal(&mut self) -> ScriptResult<Expr> {
        let open = self.advance(); // `[`
        let mut items = Vec::new();
        while !self.check(&TokenKind::RBracket) && !self.is_eof() {
            items.push(self.parse_expr()?);
            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        let close = self.expect_token(&TokenKind::RBracket, "']'")?;
        Ok(Expr::new(
            ExprKind::Array(items),
            open.span.merge(close.span),
        ))
    }

    fn parse_map_literal(&mut self) -> ScriptResult<Expr> {
        let open = self.advance(); // `{`
        let mut entries = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let key_tok = self.peek().clone();
            let key_expr = match key_tok.kind {
                TokenKind::Ident(name) => {
                    self.advance();
                    Expr::new(ExprKind::Str(name), key_tok.span)
                }
                TokenKind::String(s) => {
                    self.advance();
                    Expr::new(ExprKind::Str(s), key_tok.span)
                }
                TokenKind::InterpStart(first) => {
                    self.parse_interpolated_string(first, key_tok.span)?
                }
                _ => {
                    return Err(ScriptError::Syntax {
                        message: format!(
                            "Expected string or identifier key in map literal, found {:?}",
                            key_tok.kind
                        ),
                        span: key_tok.span,
                    });
                }
            };
            self.expect_token(&TokenKind::Colon, "':' after map key")?;
            let val_expr = self.parse_expr()?;
            entries.push((key_expr, val_expr));
            if self.check(&TokenKind::Comma) {
                self.advance();
            } else {
                break;
            }
        }
        let close = self.expect_token(&TokenKind::RBrace, "'}'")?;
        Ok(Expr::new(
            ExprKind::Map(entries),
            open.span.merge(close.span),
        ))
    }

    fn parse_if_expr(&mut self) -> ScriptResult<Expr> {
        let kw = self.advance(); // `if`
        let cond = self.parse_expr()?;
        let (then_branch, mut end_span) = self.parse_block()?;
        let else_branch = if self.check(&TokenKind::Else) {
            self.advance();
            if self.check(&TokenKind::If) {
                let nested = self.parse_if_expr()?;
                end_span = nested.span;
                Some(vec![Stmt::ExprStmt {
                    span: nested.span,
                    expr: nested,
                    has_semicolon: false,
                }])
            } else {
                let (else_stmts, else_span) = self.parse_block()?;
                end_span = else_span;
                Some(else_stmts)
            }
        } else {
            None
        };
        Ok(Expr::new(
            ExprKind::IfExpr {
                cond: Box::new(cond),
                then_branch,
                else_branch,
            },
            kw.span.merge(end_span),
        ))
    }
}
