//! Safe sandboxed `HwpScript` bytecode language and deterministic stack VM
//! for document automation, custom compliance rules, and batch transforms (Wave 16).
//!
//! 100% clean-room and 100% WASM-safe (zero `std::time`, zero filesystem/network escape):
//! - [`lexer`]: UTF-8 tokenizer with exact [`Span`] tracking and nested `${...}` string interpolation.
//! - [`ast`]: Recursive-descent + Pratt expression parser with bounded recursion depth.
//! - [`compiler`]: Single-pass lexical-scope & closure upvalue bytecode compiler producing compact
//!   [`BytecodeChunk`]s.
//! - [`vm`]: Sandboxed deterministic stack VM ([`HwpVm`]) enforcing hard `max_fuel`,
//!   `max_stack_depth`, `max_memory_bytes`, and `max_call_depth` limits.
//! - [`stdlib`]: Host standard library bound to `&mut DocumentCore`, Korean NLP (`ko_josa`,
//!   `ko_number`), strings, math, collections, and ReDoS-safe [`crate::document_core::editing::BoundedRegex`].

pub mod ast;
pub mod compiler;
pub mod lexer;
pub mod stdlib;
pub mod vm;

#[cfg(test)]
mod tests;

use crate::document_core::DocumentCore;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;

pub use ast::{
    AssignTarget, BinaryOp, Expr, ExprKind, InterpPart, Parser, Program, Stmt, UnaryOp,
    parse_program,
};
pub use compiler::{
    BytecodeChunk, Compiler, Constant, FunctionProto, OpCode, UpvalueDesc, compile_program,
    compile_source,
};
pub use lexer::{Lexer, Token, TokenKind, tokenize};
pub use stdlib::{NativeFnId, StdlibRegistry};
pub use vm::{ExecutionResult, HwpVm, Value, VmLimits, VmStats};

/// Exact source span for tokens, AST nodes, bytecode instructions, and error diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Span {
    /// 0-based UTF-8 byte offset into the source string.
    pub offset: usize,
    /// UTF-8 byte length of the spanned slice.
    pub len: usize,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column number (in Unicode scalar values).
    pub col: usize,
}

impl Span {
    /// Constructs a new source span.
    pub const fn new(offset: usize, len: usize, line: usize, col: usize) -> Self {
        Self {
            offset,
            len,
            line,
            col,
        }
    }

    /// Merges two spans from start of `self` to end of `other`.
    pub const fn merge(self, other: Self) -> Self {
        let start = if self.offset <= other.offset {
            self.offset
        } else {
            other.offset
        };
        let self_end = self.offset + self.len;
        let other_end = other.offset + other.len;
        let end = if self_end >= other_end {
            self_end
        } else {
            other_end
        };
        let (line, col) = if self.offset <= other.offset {
            (self.line, self.col)
        } else {
            (other.line, other.col)
        };
        Self {
            offset: start,
            len: end.saturating_sub(start),
            line,
            col,
        }
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "0:0")
        } else {
            write!(f, "{}:{}", self.line, self.col)
        }
    }
}

/// Structured error returned by lexing, parsing, compilation, or sandboxed VM execution.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
pub enum ScriptError {
    #[error("Syntax error at {span}: {message}")]
    Syntax { message: String, span: Span },

    #[error("Compile error at {span}: {message}")]
    Compile { message: String, span: Span },

    #[error("Out of fuel at {span}: executed {executed} steps (limit {limit})")]
    OutOfFuel {
        executed: u64,
        limit: u64,
        span: Span,
    },

    #[error("Stack overflow at {span}: depth {depth} exceeds limit {limit}")]
    StackOverflow {
        depth: usize,
        limit: usize,
        span: Span,
    },

    #[error("Call depth exceeded at {span}: depth {depth} exceeds limit {limit}")]
    CallDepthExceeded {
        depth: usize,
        limit: usize,
        span: Span,
    },

    #[error("Memory limit exceeded at {span}: {bytes} bytes exceeds limit {limit}")]
    MemoryLimitExceeded {
        bytes: usize,
        limit: usize,
        span: Span,
    },

    #[error("Type error at {span}: {message}")]
    TypeError { message: String, span: Span },

    #[error("Division by zero at {span}")]
    DivisionByZero { span: Span },

    #[error("Index out of bounds at {span}: index {index} for length {len}")]
    IndexOutOfBounds { index: i64, len: usize, span: Span },

    #[error("Undefined variable '{name}' at {span}")]
    UndefinedVariable { name: String, span: Span },

    #[error("Arity mismatch at {span}: '{name}' expected {expected}, got {got}")]
    ArityMismatch {
        name: String,
        expected: String,
        got: usize,
        span: Span,
    },

    #[error("Runtime error at {span}: {message}")]
    Runtime { message: String, span: Span },
}

impl ScriptError {
    /// Returns the source [`Span`] associated with this error.
    pub const fn span(&self) -> Span {
        match self {
            Self::Syntax { span, .. }
            | Self::Compile { span, .. }
            | Self::OutOfFuel { span, .. }
            | Self::StackOverflow { span, .. }
            | Self::CallDepthExceeded { span, .. }
            | Self::MemoryLimitExceeded { span, .. }
            | Self::TypeError { span, .. }
            | Self::DivisionByZero { span }
            | Self::IndexOutOfBounds { span, .. }
            | Self::UndefinedVariable { span, .. }
            | Self::ArityMismatch { span, .. }
            | Self::Runtime { span, .. } => *span,
        }
    }
}

/// Result alias for `HwpScript` compilation and execution.
pub type ScriptResult<T> = std::result::Result<T, ScriptError>;

/// Compiles `HwpScript` source text into a compact stack-machine [`BytecodeChunk`].
pub fn compile(source: &str) -> ScriptResult<BytecodeChunk> {
    compile_source(source)
}

/// Compiles and executes an `HwpScript` program against `&mut DocumentCore` with default
/// sandbox [`VmLimits`].
pub fn run_script(source: &str, doc: &mut DocumentCore) -> ScriptResult<ExecutionResult> {
    run_script_with_limits(source, doc, VmLimits::default())
}

/// Compiles and executes an `HwpScript` program against `&mut DocumentCore` with custom
/// sandbox [`VmLimits`].
pub fn run_script_with_limits(
    source: &str,
    doc: &mut DocumentCore,
    limits: VmLimits,
) -> ScriptResult<ExecutionResult> {
    let chunk = compile_source(source)?;
    let mut vm = HwpVm::with_limits(limits);
    vm.run(&chunk, doc)
}

/// Compiles and executes an `HwpScript` program against `&mut DocumentCore` inside a single
/// atomic `DocumentCore` transaction: commits as one Undo frame on success, and automatically
/// rolls back all mutations if the script hits an error or runs `OutOfFuel`.
pub fn run_script_transaction(
    source: &str,
    doc: &mut DocumentCore,
    label: impl Into<String>,
    limits: VmLimits,
) -> ScriptResult<ExecutionResult> {
    let chunk = compile_source(source)?;
    let mut vm = HwpVm::with_limits(limits);
    vm.run_transaction(&chunk, doc, label)
}

/// Compiles and executes a pure `HwpScript` program without an attached document (useful for
/// expressions, Korean NLP helpers, compliance predicates, and unit tests).
pub fn run_script_standalone(source: &str, limits: VmLimits) -> ScriptResult<ExecutionResult> {
    let chunk = compile_source(source)?;
    let mut vm = HwpVm::with_limits(limits);
    vm.run_standalone(&chunk)
}

/// Compiles and executes an `HwpScript` program against `&mut DocumentCore` with pre-populated
/// global variables.
pub fn run_script_with_globals(
    source: &str,
    doc: &mut DocumentCore,
    globals: BTreeMap<String, Value>,
    limits: VmLimits,
) -> ScriptResult<ExecutionResult> {
    let chunk = compile_source(source)?;
    let mut vm = HwpVm::with_limits(limits);
    for (k, v) in globals {
        vm.set_global(k, v);
    }
    vm.run(&chunk, doc)
}
