//! Single-pass lexical-scope and closure-upvalue bytecode compiler for `HwpScript`.
//!
//! Compiles an [`ast::Program`] into a compact, serializable stack-machine [`BytecodeChunk`]
//! with 1:1 instruction-to-[`Span`] source mapping for precise runtime error diagnostics.

use crate::document_core::scripting::ast::{
    self, AssignTarget, BinaryOp, Expr, ExprKind, InterpPart, Program, Stmt, UnaryOp,
};
use crate::document_core::scripting::{ScriptError, ScriptResult, Span};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Constant pool entry stored inside a [`BytecodeChunk`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Constant {
    Int(i64),
    Float(f64),
    Str(String),
}

/// Describes how a closure captures a single upvalue from its enclosing frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpvalueDesc {
    /// If `true`, captures a local slot in the immediately enclosing call frame;
    /// if `false`, captures an existing upvalue from the immediately enclosing closure.
    pub is_local: bool,
    pub index: u16,
}

/// Compact stack-machine bytecode instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpCode {
    // Constants & literals
    Const(u32),
    Null,
    True,
    False,

    // Stack manipulation
    Pop,
    Dup,
    Dup2,

    // Lexical locals, closure upvalues, and globals
    GetLocal(u16),
    SetLocal(u16),
    GetUpvalue(u16),
    SetUpvalue(u16),
    CloseUpvalue,
    GetGlobal(u32),
    SetGlobal(u32),
    DefineGlobal(u32),

    // Collections & string interpolation
    BuildArray(u32),
    BuildMap(u32),
    GetIndex,
    SetIndex,
    ConcatStr(u32),

    // Arithmetic, unary, and comparisons
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Pos,
    Not,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,

    // Control flow (relative signed offsets from the instruction *after* the jump)
    Jump(i32),
    JumpIfFalse(i32),
    JumpIfFalsePeek(i32),
    JumpIfTruePeek(i32),

    // Iteration (`for x in iter`)
    MakeIter,
    IterNext {
        items_slot: u16,
        idx_slot: u16,
        jump_if_done: i32,
    },

    // Functions & closures
    MakeClosure(u32),
    Call(u8),
    Return,
}

/// Compiled function or top-level script prototype.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionProto {
    pub name: String,
    pub arity: u8,
    pub code: Vec<OpCode>,
    pub spans: Vec<Span>,
    pub upvalues: Vec<UpvalueDesc>,
}

/// Compiled `HwpScript` bytecode module ready for execution on [`super::vm::HwpVm`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BytecodeChunk {
    pub functions: Vec<FunctionProto>,
    pub constants: Vec<Constant>,
    pub entry: u32,
}

impl BytecodeChunk {
    /// Produces a human-readable bytecode disassembly useful for debugging and tests.
    pub fn disassemble(&self) -> String {
        let mut out = String::new();
        for (f_idx, func) in self.functions.iter().enumerate() {
            let _ = writeln!(
                out,
                "== fn#{f_idx} {} (arity={}, upvalues={}) ==",
                func.name,
                func.arity,
                func.upvalues.len()
            );
            for (ip, op) in func.code.iter().enumerate() {
                let span = func.spans.get(ip).copied().unwrap_or_default();
                let _ = writeln!(out, "  {ip:04} [{span}] {op:?}");
            }
        }
        out
    }
}

/// Lexes, parses, and compiles `HwpScript` source text into a [`BytecodeChunk`].
pub fn compile_source(source: &str) -> ScriptResult<BytecodeChunk> {
    let program = ast::parse_program(source)?;
    compile_program(&program)
}

/// Compiles an [`ast::Program`] into a [`BytecodeChunk`].
pub fn compile_program(program: &Program) -> ScriptResult<BytecodeChunk> {
    Compiler::new().compile(program)
}

#[derive(Debug, Clone)]
struct LocalSlot {
    name: String,
    depth: usize,
    is_captured: bool,
}

#[derive(Debug, Clone)]
struct LoopContext {
    continue_target: usize,
    /// Local scope depth at loop entry (locals with `depth > unwind_depth` are popped on break/continue).
    unwind_depth: usize,
    break_jumps: Vec<usize>,
}

#[derive(Debug)]
struct CompilerFrame {
    proto: FunctionProto,
    locals: Vec<LocalSlot>,
    scope_depth: usize,
    loops: Vec<LoopContext>,
    is_top_level: bool,
}

impl CompilerFrame {
    fn new(name: String, arity: u8, is_top_level: bool) -> Self {
        // Slot 0 is reserved for the closure/script itself.
        let locals = vec![LocalSlot {
            name: String::new(),
            depth: 0,
            is_captured: false,
        }];
        Self {
            proto: FunctionProto {
                name,
                arity,
                code: Vec::new(),
                spans: Vec::new(),
                upvalues: Vec::new(),
            },
            locals,
            scope_depth: 0,
            loops: Vec::new(),
            is_top_level,
        }
    }

    fn emit(&mut self, op: OpCode, span: Span) -> usize {
        let idx = self.proto.code.len();
        self.proto.code.push(op);
        self.proto.spans.push(span);
        idx
    }

    fn current_ip(&self) -> usize {
        self.proto.code.len()
    }
}

/// Bytecode compiler translating `HwpScript` AST into [`BytecodeChunk`].
pub struct Compiler {
    frames: Vec<CompilerFrame>,
    finished_functions: Vec<Option<FunctionProto>>,
    constants: Vec<Constant>,
    anon_counter: usize,
}

impl Default for Compiler {
    fn default() -> Self {
        Self::new()
    }
}

impl Compiler {
    pub fn new() -> Self {
        Self {
            frames: Vec::new(),
            finished_functions: Vec::new(),
            constants: Vec::new(),
            anon_counter: 0,
        }
    }

    pub fn compile(mut self, program: &Program) -> ScriptResult<BytecodeChunk> {
        let entry_idx = self.reserve_function_slot();
        self.frames
            .push(CompilerFrame::new("<script>".to_string(), 0, true));

        let last_idx = program.stmts.len().checked_sub(1);
        let mut returned_tail = false;

        for (i, stmt) in program.stmts.iter().enumerate() {
            if Some(i) == last_idx
                && let Stmt::ExprStmt { expr, span, .. } = stmt
            {
                self.compile_expr(expr)?;
                self.frame_mut().emit(OpCode::Return, *span);
                returned_tail = true;
                break;
            }
            self.compile_stmt(stmt)?;
        }

        if !returned_tail {
            let end_span = program.stmts.last().map_or_else(Span::default, Stmt::span);
            self.frame_mut().emit(OpCode::Null, end_span);
            self.frame_mut().emit(OpCode::Return, end_span);
        }

        let Some(top_frame) = self.frames.pop() else {
            return Err(ScriptError::Compile {
                message: "Missing top-level compiler frame".to_string(),
                span: Span::default(),
            });
        };
        self.finished_functions[entry_idx as usize] = Some(top_frame.proto);

        let functions = self
            .finished_functions
            .into_iter()
            .map(|f| {
                f.ok_or_else(|| ScriptError::Compile {
                    message: "Unfinished reserved function slot".to_string(),
                    span: Span::default(),
                })
            })
            .collect::<ScriptResult<Vec<_>>>()?;

        Ok(BytecodeChunk {
            functions,
            constants: self.constants,
            entry: entry_idx,
        })
    }

    fn reserve_function_slot(&mut self) -> u32 {
        let idx = self.finished_functions.len() as u32;
        self.finished_functions.push(None);
        idx
    }

    fn frame(&self) -> &CompilerFrame {
        let idx = self.frames.len() - 1;
        &self.frames[idx]
    }

    fn frame_mut(&mut self) -> &mut CompilerFrame {
        let idx = self.frames.len() - 1;
        &mut self.frames[idx]
    }

    fn is_global_scope(&self) -> bool {
        let f = self.frame();
        f.is_top_level && f.scope_depth == 0
    }

    fn add_constant(&mut self, constant: Constant) -> u32 {
        // Deduplicate strings and integers to keep chunks compact.
        if let Some(pos) = self.constants.iter().position(|c| c == &constant) {
            return pos as u32;
        }
        let idx = self.constants.len() as u32;
        self.constants.push(constant);
        idx
    }

    fn add_string_const(&mut self, s: &str) -> u32 {
        self.add_constant(Constant::Str(s.to_string()))
    }

    fn begin_scope(&mut self) {
        self.frame_mut().scope_depth += 1;
    }

    fn end_scope(&mut self, span: Span) {
        let f = self.frame_mut();
        f.scope_depth = f.scope_depth.saturating_sub(1);
        let target_depth = f.scope_depth;
        while let Some(last) = f.locals.last() {
            if last.depth > target_depth {
                let captured = last.is_captured;
                f.locals.pop();
                if captured {
                    f.emit(OpCode::CloseUpvalue, span);
                } else {
                    f.emit(OpCode::Pop, span);
                }
            } else {
                break;
            }
        }
    }

    /// Emits `Pop`/`CloseUpvalue` for all locals strictly deeper than `unwind_depth`
    /// WITHOUT mutating `frame.locals` (used by `break`/`continue` jumps inside a block).
    fn emit_unwind_to_depth(&mut self, unwind_depth: usize, span: Span) {
        let ops: Vec<OpCode> = self
            .frame()
            .locals
            .iter()
            .rev()
            .take_while(|loc| loc.depth > unwind_depth)
            .map(|loc| {
                if loc.is_captured {
                    OpCode::CloseUpvalue
                } else {
                    OpCode::Pop
                }
            })
            .collect();
        let f = self.frame_mut();
        for op in ops {
            f.emit(op, span);
        }
    }

    fn declare_local(&mut self, name: String, span: Span) -> ScriptResult<u16> {
        let f = self.frame_mut();
        if f.locals.len() >= u16::MAX as usize {
            return Err(ScriptError::Compile {
                message: "Too many local variables in function".to_string(),
                span,
            });
        }
        let depth = f.scope_depth;
        let slot = f.locals.len() as u16;
        f.locals.push(LocalSlot {
            name,
            depth,
            is_captured: false,
        });
        Ok(slot)
    }

    /// Reserves an anonymous stack slot for an intermediate expression value so nested
    /// `IfExpr` blocks and locals compute exact VM stack indices.
    fn push_temp_slot(&mut self, span: Span) -> ScriptResult<()> {
        self.declare_local(String::new(), span)?;
        Ok(())
    }

    /// Releases `count` anonymous temporary expression slots after their consuming opcode.
    fn pop_temp_slots(&mut self, count: usize) {
        let locals = &mut self.frame_mut().locals;
        let new_len = locals.len().saturating_sub(count);
        locals.truncate(new_len);
    }

    fn resolve_local_in(frame: &CompilerFrame, name: &str) -> Option<u16> {
        for (i, loc) in frame.locals.iter().enumerate().rev() {
            if !loc.name.is_empty() && loc.name == name {
                return Some(i as u16);
            }
        }
        None
    }

    fn add_upvalue(
        &mut self,
        frame_idx: usize,
        desc: UpvalueDesc,
        span: Span,
    ) -> ScriptResult<u16> {
        let upvalues = &mut self.frames[frame_idx].proto.upvalues;
        if let Some(pos) = upvalues.iter().position(|u| *u == desc) {
            return Ok(pos as u16);
        }
        if upvalues.len() >= u16::MAX as usize {
            return Err(ScriptError::Compile {
                message: "Too many captured closure upvalues".to_string(),
                span,
            });
        }
        let idx = upvalues.len() as u16;
        upvalues.push(desc);
        Ok(idx)
    }

    fn resolve_upvalue(
        &mut self,
        frame_idx: usize,
        name: &str,
        span: Span,
    ) -> ScriptResult<Option<u16>> {
        if frame_idx == 0 {
            return Ok(None);
        }
        let enclosing_idx = frame_idx - 1;
        if let Some(local_slot) = Self::resolve_local_in(&self.frames[enclosing_idx], name) {
            self.frames[enclosing_idx].locals[local_slot as usize].is_captured = true;
            let uv = self.add_upvalue(
                frame_idx,
                UpvalueDesc {
                    is_local: true,
                    index: local_slot,
                },
                span,
            )?;
            return Ok(Some(uv));
        }
        if let Some(parent_uv) = self.resolve_upvalue(enclosing_idx, name, span)? {
            let uv = self.add_upvalue(
                frame_idx,
                UpvalueDesc {
                    is_local: false,
                    index: parent_uv,
                },
                span,
            )?;
            return Ok(Some(uv));
        }
        Ok(None)
    }

    fn emit_jump(&mut self, op: OpCode, span: Span) -> usize {
        self.frame_mut().emit(op, span)
    }

    fn patch_jump(&mut self, jump_ip: usize, target_ip: usize, span: Span) -> ScriptResult<()> {
        let rel = (target_ip as isize) - ((jump_ip + 1) as isize);
        let rel_i32 = i32::try_from(rel).map_err(|_| ScriptError::Compile {
            message: "Jump target distance exceeds bytecode limit".to_string(),
            span,
        })?;
        let slot = &mut self.frame_mut().proto.code[jump_ip];
        match slot {
            OpCode::Jump(off)
            | OpCode::JumpIfFalse(off)
            | OpCode::JumpIfFalsePeek(off)
            | OpCode::JumpIfTruePeek(off) => *off = rel_i32,
            OpCode::IterNext { jump_if_done, .. } => *jump_if_done = rel_i32,
            _ => unreachable!("patch_jump called on non-jump opcode"),
        }
        Ok(())
    }

    fn emit_loop_back(&mut self, target_ip: usize, span: Span) -> ScriptResult<()> {
        let next_ip = self.frame().current_ip() + 1;
        let rel = (target_ip as isize) - (next_ip as isize);
        let rel_i32 = i32::try_from(rel).map_err(|_| ScriptError::Compile {
            message: "Loop body exceeds bytecode jump limit".to_string(),
            span,
        })?;
        self.frame_mut().emit(OpCode::Jump(rel_i32), span);
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Statement Compilation
    // -----------------------------------------------------------------------

    fn compile_stmt(&mut self, stmt: &Stmt) -> ScriptResult<()> {
        match stmt {
            Stmt::Let { name, init, span } => {
                self.compile_expr(init)?;
                if self.is_global_scope() {
                    let name_idx = self.add_string_const(name);
                    self.frame_mut().emit(OpCode::DefineGlobal(name_idx), *span);
                } else {
                    self.declare_local(name.clone(), *span)?;
                }
                Ok(())
            }
            Stmt::FnDecl {
                name,
                params,
                body,
                span,
            } => {
                if self.is_global_scope() {
                    let proto_idx = self.compile_function(name.clone(), params, body, *span)?;
                    self.frame_mut().emit(OpCode::MakeClosure(proto_idx), *span);
                    let name_idx = self.add_string_const(name);
                    self.frame_mut().emit(OpCode::DefineGlobal(name_idx), *span);
                } else {
                    // Pre-bind local slot with `Null` so nested recursive functions can capture themselves.
                    self.frame_mut().emit(OpCode::Null, *span);
                    let slot = self.declare_local(name.clone(), *span)?;
                    let proto_idx = self.compile_function(name.clone(), params, body, *span)?;
                    self.frame_mut().emit(OpCode::MakeClosure(proto_idx), *span);
                    self.frame_mut().emit(OpCode::SetLocal(slot), *span);
                    self.frame_mut().emit(OpCode::Pop, *span);
                }
                Ok(())
            }
            Stmt::If {
                cond,
                then_branch,
                else_branch,
                span,
            } => {
                self.compile_expr(cond)?;
                let jump_to_else = self.emit_jump(OpCode::JumpIfFalse(0), *span);

                self.begin_scope();
                for s in then_branch {
                    self.compile_stmt(s)?;
                }
                self.end_scope(*span);

                if let Some(else_stmts) = else_branch {
                    let jump_over_else = self.emit_jump(OpCode::Jump(0), *span);
                    let else_ip = self.frame().current_ip();
                    self.patch_jump(jump_to_else, else_ip, *span)?;

                    self.begin_scope();
                    for s in else_stmts {
                        self.compile_stmt(s)?;
                    }
                    self.end_scope(*span);

                    let end_ip = self.frame().current_ip();
                    self.patch_jump(jump_over_else, end_ip, *span)?;
                } else {
                    let end_ip = self.frame().current_ip();
                    self.patch_jump(jump_to_else, end_ip, *span)?;
                }
                Ok(())
            }
            Stmt::While { cond, body, span } => {
                let loop_start = self.frame().current_ip();
                self.compile_expr(cond)?;
                let exit_jump = self.emit_jump(OpCode::JumpIfFalse(0), *span);

                let unwind_depth = self.frame().scope_depth;
                self.frame_mut().loops.push(LoopContext {
                    continue_target: loop_start,
                    unwind_depth,
                    break_jumps: Vec::new(),
                });

                self.begin_scope();
                for s in body {
                    self.compile_stmt(s)?;
                }
                self.end_scope(*span);

                self.emit_loop_back(loop_start, *span)?;

                let loop_exit = self.frame().current_ip();
                self.patch_jump(exit_jump, loop_exit, *span)?;

                let Some(loop_ctx) = self.frame_mut().loops.pop() else {
                    return Err(ScriptError::Compile {
                        message: "Missing while-loop context".to_string(),
                        span: *span,
                    });
                };
                for bj in loop_ctx.break_jumps {
                    self.patch_jump(bj, loop_exit, *span)?;
                }
                Ok(())
            }
            Stmt::ForIn {
                var,
                iter,
                body,
                span,
            } => {
                // Outer scope holds hidden `__iter_items` and `__iter_idx` locals.
                self.begin_scope();
                self.compile_expr(iter)?;
                self.frame_mut().emit(OpCode::MakeIter, *span);
                let items_slot = self.declare_local(String::new(), *span)?;

                let zero_const = self.add_constant(Constant::Int(0));
                self.frame_mut().emit(OpCode::Const(zero_const), *span);
                let idx_slot = self.declare_local(String::new(), *span)?;

                let loop_start = self.frame().current_ip();
                let iter_done_jump = self.emit_jump(
                    OpCode::IterNext {
                        items_slot,
                        idx_slot,
                        jump_if_done: 0,
                    },
                    *span,
                );

                // Inner scope holds the iteration variable `var` so closures capturing it
                // receive a fresh upvalue cell per iteration.
                let unwind_depth = self.frame().scope_depth;
                self.begin_scope();
                self.declare_local(var.clone(), *span)?;

                self.frame_mut().loops.push(LoopContext {
                    continue_target: loop_start,
                    unwind_depth,
                    break_jumps: Vec::new(),
                });

                for s in body {
                    self.compile_stmt(s)?;
                }

                let Some(loop_ctx) = self.frame_mut().loops.pop() else {
                    return Err(ScriptError::Compile {
                        message: "Missing for-in loop context".to_string(),
                        span: *span,
                    });
                };
                self.end_scope(*span); // pops/closes `var`
                self.emit_loop_back(loop_start, *span)?;

                let loop_exit = self.frame().current_ip();
                self.patch_jump(iter_done_jump, loop_exit, *span)?;
                for bj in loop_ctx.break_jumps {
                    self.patch_jump(bj, loop_exit, *span)?;
                }

                self.end_scope(*span); // pops hidden `__iter_idx` and `__iter_items`
                Ok(())
            }
            Stmt::Return { value, span } => {
                if let Some(expr) = value {
                    self.compile_expr(expr)?;
                } else {
                    self.frame_mut().emit(OpCode::Null, *span);
                }
                self.frame_mut().emit(OpCode::Return, *span);
                Ok(())
            }
            Stmt::Break { span } => {
                let Some(unwind_depth) = self.frame().loops.last().map(|l| l.unwind_depth) else {
                    return Err(ScriptError::Compile {
                        message: "'break' used outside of a loop".to_string(),
                        span: *span,
                    });
                };
                self.emit_unwind_to_depth(unwind_depth, *span);
                let jmp = self.emit_jump(OpCode::Jump(0), *span);
                let Some(loop_ctx) = self.frame_mut().loops.last_mut() else {
                    return Err(ScriptError::Compile {
                        message: "'break' used outside of a loop".to_string(),
                        span: *span,
                    });
                };
                loop_ctx.break_jumps.push(jmp);
                Ok(())
            }
            Stmt::Continue { span } => {
                let Some((target, unwind_depth)) = self
                    .frame()
                    .loops
                    .last()
                    .map(|l| (l.continue_target, l.unwind_depth))
                else {
                    return Err(ScriptError::Compile {
                        message: "'continue' used outside of a loop".to_string(),
                        span: *span,
                    });
                };
                self.emit_unwind_to_depth(unwind_depth, *span);
                self.emit_loop_back(target, *span)?;
                Ok(())
            }
            Stmt::Block { stmts, span } => {
                self.begin_scope();
                for s in stmts {
                    self.compile_stmt(s)?;
                }
                self.end_scope(*span);
                Ok(())
            }
            Stmt::ExprStmt { expr, span, .. } => {
                self.compile_expr(expr)?;
                self.frame_mut().emit(OpCode::Pop, *span);
                Ok(())
            }
        }
    }

    fn compile_function(
        &mut self,
        name: String,
        params: &[String],
        body: &[Stmt],
        span: Span,
    ) -> ScriptResult<u32> {
        // Validate duplicate parameter names.
        for i in 0..params.len() {
            for j in (i + 1)..params.len() {
                if params[i] == params[j] {
                    return Err(ScriptError::Compile {
                        message: format!("Duplicate parameter name '{}'", params[i]),
                        span,
                    });
                }
            }
        }

        let slot_idx = self.reserve_function_slot();
        let arity = u8::try_from(params.len()).map_err(|_| ScriptError::Compile {
            message: "Function arity exceeds 255 parameters".to_string(),
            span,
        })?;
        self.frames.push(CompilerFrame::new(name, arity, false));
        self.begin_scope();
        for p in params {
            self.declare_local(p.clone(), span)?;
        }

        let last_idx = body.len().checked_sub(1);
        let mut emitted_tail_return = false;
        for (i, stmt) in body.iter().enumerate() {
            if Some(i) == last_idx
                && let Stmt::ExprStmt {
                    expr,
                    has_semicolon: false,
                    span: expr_span,
                } = stmt
            {
                self.compile_expr(expr)?;
                self.frame_mut().emit(OpCode::Return, *expr_span);
                emitted_tail_return = true;
                break;
            }
            self.compile_stmt(stmt)?;
        }

        if !emitted_tail_return {
            self.frame_mut().emit(OpCode::Null, span);
            self.frame_mut().emit(OpCode::Return, span);
        }

        let Some(finished) = self.frames.pop() else {
            return Err(ScriptError::Compile {
                message: "Missing function compiler frame".to_string(),
                span,
            });
        };
        self.finished_functions[slot_idx as usize] = Some(finished.proto);
        Ok(slot_idx)
    }

    // -----------------------------------------------------------------------
    // Expression Compilation
    // -----------------------------------------------------------------------

    fn compile_expr(&mut self, expr: &Expr) -> ScriptResult<()> {
        let span = expr.span;
        match &expr.kind {
            ExprKind::Null => {
                self.frame_mut().emit(OpCode::Null, span);
            }
            ExprKind::Bool(true) => {
                self.frame_mut().emit(OpCode::True, span);
            }
            ExprKind::Bool(false) => {
                self.frame_mut().emit(OpCode::False, span);
            }
            ExprKind::Int(n) => {
                let idx = self.add_constant(Constant::Int(*n));
                self.frame_mut().emit(OpCode::Const(idx), span);
            }
            ExprKind::Float(f) => {
                let idx = self.add_constant(Constant::Float(*f));
                self.frame_mut().emit(OpCode::Const(idx), span);
            }
            ExprKind::Str(s) => {
                let idx = self.add_string_const(s);
                self.frame_mut().emit(OpCode::Const(idx), span);
            }
            ExprKind::InterpolatedString(parts) => {
                if parts.is_empty() {
                    let idx = self.add_string_const("");
                    self.frame_mut().emit(OpCode::Const(idx), span);
                } else {
                    for part in parts {
                        match part {
                            InterpPart::Literal(s) => {
                                let idx = self.add_string_const(s);
                                self.frame_mut().emit(OpCode::Const(idx), span);
                            }
                            InterpPart::Expr(e) => {
                                self.compile_expr(e)?;
                            }
                        }
                        self.push_temp_slot(span)?;
                    }
                    self.frame_mut()
                        .emit(OpCode::ConcatStr(parts.len() as u32), span);
                    self.pop_temp_slots(parts.len());
                }
            }
            ExprKind::Ident(name) => {
                self.compile_get_var(name, span)?;
            }
            ExprKind::Array(items) => {
                for item in items {
                    self.compile_expr(item)?;
                    self.push_temp_slot(span)?;
                }
                self.frame_mut()
                    .emit(OpCode::BuildArray(items.len() as u32), span);
                self.pop_temp_slots(items.len());
            }
            ExprKind::Map(entries) => {
                for (k, v) in entries {
                    self.compile_expr(k)?;
                    self.push_temp_slot(span)?;
                    self.compile_expr(v)?;
                    self.push_temp_slot(span)?;
                }
                self.frame_mut()
                    .emit(OpCode::BuildMap(entries.len() as u32), span);
                self.pop_temp_slots(entries.len() * 2);
            }
            ExprKind::Unary { op, expr: inner } => {
                self.compile_expr(inner)?;
                let code = match op {
                    UnaryOp::Neg => OpCode::Neg,
                    UnaryOp::Pos => OpCode::Pos,
                    UnaryOp::Not => OpCode::Not,
                };
                self.frame_mut().emit(code, span);
            }
            ExprKind::Binary { op, left, right } => match op {
                BinaryOp::And => {
                    self.compile_expr(left)?;
                    let end_jmp = self.emit_jump(OpCode::JumpIfFalsePeek(0), span);
                    self.frame_mut().emit(OpCode::Pop, span);
                    self.compile_expr(right)?;
                    let end_ip = self.frame().current_ip();
                    self.patch_jump(end_jmp, end_ip, span)?;
                }
                BinaryOp::Or => {
                    self.compile_expr(left)?;
                    let end_jmp = self.emit_jump(OpCode::JumpIfTruePeek(0), span);
                    self.frame_mut().emit(OpCode::Pop, span);
                    self.compile_expr(right)?;
                    let end_ip = self.frame().current_ip();
                    self.patch_jump(end_jmp, end_ip, span)?;
                }
                other => {
                    self.compile_expr(left)?;
                    self.push_temp_slot(span)?;
                    self.compile_expr(right)?;
                    let code = binary_op_to_opcode(*other);
                    self.frame_mut().emit(code, span);
                    self.pop_temp_slots(1);
                }
            },
            ExprKind::Assign { target, op, value } => match target {
                AssignTarget::Ident(name) => {
                    if let Some(bin_op) = op {
                        self.compile_get_var(name, span)?;
                        self.push_temp_slot(span)?;
                        self.compile_expr(value)?;
                        self.frame_mut().emit(binary_op_to_opcode(*bin_op), span);
                        self.pop_temp_slots(1);
                    } else {
                        self.compile_expr(value)?;
                    }
                    self.compile_set_var(name, span)?;
                }
                AssignTarget::Index { object, index } => {
                    self.compile_expr(object)?;
                    self.push_temp_slot(span)?;
                    self.compile_expr(index)?;
                    self.push_temp_slot(span)?;
                    if let Some(bin_op) = op {
                        self.frame_mut().emit(OpCode::Dup2, span);
                        self.frame_mut().emit(OpCode::GetIndex, span);
                        self.push_temp_slot(span)?;
                        self.compile_expr(value)?;
                        self.frame_mut().emit(binary_op_to_opcode(*bin_op), span);
                        self.pop_temp_slots(1);
                    } else {
                        self.compile_expr(value)?;
                    }
                    self.frame_mut().emit(OpCode::SetIndex, span);
                    self.pop_temp_slots(2);
                }
            },
            ExprKind::Index { object, index } => {
                self.compile_expr(object)?;
                self.push_temp_slot(span)?;
                self.compile_expr(index)?;
                self.frame_mut().emit(OpCode::GetIndex, span);
                self.pop_temp_slots(1);
            }
            ExprKind::Call { callee, args } => {
                self.compile_expr(callee)?;
                self.push_temp_slot(span)?;
                for arg in args {
                    self.compile_expr(arg)?;
                    self.push_temp_slot(span)?;
                }
                let argc = u8::try_from(args.len()).map_err(|_| ScriptError::Compile {
                    message: "Call argument count exceeds 255".to_string(),
                    span,
                })?;
                self.frame_mut().emit(OpCode::Call(argc), span);
                self.pop_temp_slots(1 + args.len());
            }
            ExprKind::FnExpr { params, body } => {
                self.anon_counter += 1;
                let name = format!("<lambda#{}>", self.anon_counter);
                let proto_idx = self.compile_function(name, params, body, span)?;
                self.frame_mut().emit(OpCode::MakeClosure(proto_idx), span);
            }
            ExprKind::IfExpr {
                cond,
                then_branch,
                else_branch,
            } => {
                // Allocate a hidden result slot on the stack that survives branch scope unwinding.
                self.frame_mut().emit(OpCode::Null, span);
                let res_slot = self.declare_local(String::new(), span)?;

                self.compile_expr(cond)?;
                let jump_to_else = self.emit_jump(OpCode::JumpIfFalse(0), span);

                self.compile_block_into_slot(then_branch, res_slot, span)?;

                if let Some(else_stmts) = else_branch {
                    let jump_over_else = self.emit_jump(OpCode::Jump(0), span);
                    let else_ip = self.frame().current_ip();
                    self.patch_jump(jump_to_else, else_ip, span)?;

                    self.compile_block_into_slot(else_stmts, res_slot, span)?;

                    let end_ip = self.frame().current_ip();
                    self.patch_jump(jump_over_else, end_ip, span)?;
                } else {
                    let end_ip = self.frame().current_ip();
                    self.patch_jump(jump_to_else, end_ip, span)?;
                }

                // Release the hidden local descriptor while leaving the value on top of the stack.
                self.frame_mut().locals.pop();
            }
        }
        Ok(())
    }

    fn compile_block_into_slot(
        &mut self,
        stmts: &[Stmt],
        target_slot: u16,
        span: Span,
    ) -> ScriptResult<()> {
        self.begin_scope();
        let last_idx = stmts.len().checked_sub(1);
        for (i, s) in stmts.iter().enumerate() {
            if Some(i) == last_idx
                && let Stmt::ExprStmt {
                    expr,
                    has_semicolon: false,
                    span: expr_span,
                } = s
            {
                self.compile_expr(expr)?;
                self.frame_mut()
                    .emit(OpCode::SetLocal(target_slot), *expr_span);
                self.frame_mut().emit(OpCode::Pop, *expr_span);
                continue;
            }
            self.compile_stmt(s)?;
        }
        self.end_scope(span);
        Ok(())
    }

    fn compile_get_var(&mut self, name: &str, span: Span) -> ScriptResult<()> {
        let cur_idx = self.frames.len() - 1;
        if let Some(slot) = Self::resolve_local_in(&self.frames[cur_idx], name) {
            self.frame_mut().emit(OpCode::GetLocal(slot), span);
            return Ok(());
        }
        if let Some(uv) = self.resolve_upvalue(cur_idx, name, span)? {
            self.frame_mut().emit(OpCode::GetUpvalue(uv), span);
            return Ok(());
        }
        let name_idx = self.add_string_const(name);
        self.frame_mut().emit(OpCode::GetGlobal(name_idx), span);
        Ok(())
    }

    fn compile_set_var(&mut self, name: &str, span: Span) -> ScriptResult<()> {
        let cur_idx = self.frames.len() - 1;
        if let Some(slot) = Self::resolve_local_in(&self.frames[cur_idx], name) {
            self.frame_mut().emit(OpCode::SetLocal(slot), span);
            return Ok(());
        }
        if let Some(uv) = self.resolve_upvalue(cur_idx, name, span)? {
            self.frame_mut().emit(OpCode::SetUpvalue(uv), span);
            return Ok(());
        }
        let name_idx = self.add_string_const(name);
        self.frame_mut().emit(OpCode::SetGlobal(name_idx), span);
        Ok(())
    }
}

fn binary_op_to_opcode(op: BinaryOp) -> OpCode {
    match op {
        BinaryOp::Add => OpCode::Add,
        BinaryOp::Sub => OpCode::Sub,
        BinaryOp::Mul => OpCode::Mul,
        BinaryOp::Div => OpCode::Div,
        BinaryOp::Mod => OpCode::Mod,
        BinaryOp::Eq => OpCode::Eq,
        BinaryOp::Ne => OpCode::Ne,
        BinaryOp::Lt => OpCode::Lt,
        BinaryOp::Le => OpCode::Le,
        BinaryOp::Gt => OpCode::Gt,
        BinaryOp::Ge => OpCode::Ge,
        BinaryOp::And | BinaryOp::Or => {
            unreachable!("short-circuit logical ops handled separately")
        }
    }
}
