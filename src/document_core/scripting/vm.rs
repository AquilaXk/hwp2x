//! Deterministic sandboxed stack-machine VM (`HwpVm`) for `HwpScript`.
//!
//! Enforces hard resource guardrails on every execution:
//! - `max_fuel`: instruction & host-work step budget (prevents infinite loops / CPU DoS)
//! - `max_stack_depth`: operand stack cap
//! - `max_memory_bytes`: exact cycle-safe live memory accounting for strings/arrays/maps/closures
//! - `max_call_depth`: call frame nesting cap (prevents infinite recursion)
//!
//! 100% pure Rust & WASM-safe (zero `std::time`, zero filesystem/network/env access).

use crate::document_core::DocumentCore;
use crate::document_core::scripting::compiler::{BytecodeChunk, Constant, OpCode};
use crate::document_core::scripting::stdlib::{NativeFnId, StdlibRegistry};
use crate::document_core::scripting::{ScriptError, ScriptResult, Span};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::rc::Rc;

const MAX_VALUE_DEPTH: usize = 64;
const VALUE_SLOT_BYTES: usize = 32;
const MAP_ENTRY_OVERHEAD: usize = 48;

/// Hard sandbox resource limits enforced by [`HwpVm`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmLimits {
    /// Maximum instruction/work steps before returning [`ScriptError::OutOfFuel`].
    pub max_fuel: u64,
    /// Maximum number of values simultaneously on the VM operand stack.
    pub max_stack_depth: usize,
    /// Maximum tracked live heap bytes across strings, arrays, maps, and closures.
    pub max_memory_bytes: usize,
    /// Maximum nested function call frames before returning [`ScriptError::CallDepthExceeded`].
    pub max_call_depth: usize,
}

impl Default for VmLimits {
    fn default() -> Self {
        Self {
            max_fuel: 1_000_000,
            max_stack_depth: 4_096,
            max_memory_bytes: 16 * 1024 * 1024,
            max_call_depth: 128,
        }
    }
}

/// Deterministic execution telemetry collected during a VM run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VmStats {
    pub fuel_used: u64,
    pub peak_stack_depth: usize,
    pub peak_memory_bytes: usize,
    pub peak_call_depth: usize,
}

/// Result returned by [`HwpVm::run`], [`HwpVm::run_transaction`], or [`HwpVm::run_standalone`].
#[derive(Debug, Clone)]
pub struct ExecutionResult {
    pub value: Value,
    pub output: Vec<String>,
    pub stats: VmStats,
}

/// Open or closed lexical upvalue shared between an enclosing frame and closures.
#[derive(Debug, Clone)]
pub(crate) enum UpvalueState {
    Open(usize),
    Closed(Value),
}

/// Runtime closure object pairing a compiled function index with captured upvalues.
#[derive(Debug, Clone)]
pub struct ClosureObj {
    pub func_idx: u32,
    pub(crate) upvalues: Vec<Rc<RefCell<UpvalueState>>>,
}

/// Dynamically typed runtime value inside [`HwpVm`].
#[derive(Clone)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(Rc<String>),
    Array(Rc<RefCell<Vec<Value>>>),
    Map(Rc<RefCell<BTreeMap<String, Value>>>),
    Closure(Rc<ClosureObj>),
    NativeFn(NativeFnId),
}

impl Value {
    pub fn str_val(s: impl Into<String>) -> Self {
        Self::Str(Rc::new(s.into()))
    }

    pub fn array(items: Vec<Value>) -> Self {
        Self::Array(Rc::new(RefCell::new(items)))
    }

    pub fn map(entries: BTreeMap<String, Value>) -> Self {
        Self::Map(Rc::new(RefCell::new(entries)))
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "null",
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "string",
            Self::Array(_) => "array",
            Self::Map(_) => "map",
            Self::Closure(_) | Self::NativeFn(_) => "function",
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => *f != 0.0 && !f.is_nan(),
            Self::Str(s) => !s.is_empty(),
            Self::Array(a) => !a.borrow().is_empty(),
            Self::Map(m) => !m.borrow().is_empty(),
            Self::Closure(_) | Self::NativeFn(_) => true,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_float(&self) -> Option<f64> {
        match self {
            Self::Int(n) => Some(*n as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Formats the value for string interpolation, `str(v)`, and `print(...)`.
    pub fn display_string(&self) -> String {
        let mut out = String::new();
        self.write_display(&mut out, 0);
        out
    }

    fn write_display(&self, out: &mut String, depth: usize) {
        if depth > MAX_VALUE_DEPTH {
            out.push_str("<...>");
            return;
        }
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Int(n) => out.push_str(&n.to_string()),
            Self::Float(f) => {
                if f.fract() == 0.0 && f.is_finite() {
                    out.push_str(&format!("{f:.1}"));
                } else {
                    out.push_str(&f.to_string());
                }
            }
            Self::Str(s) => out.push_str(s),
            Self::Array(arr) => {
                out.push('[');
                let borrowed = arr.borrow();
                for (i, item) in borrowed.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    item.write_display(out, depth + 1);
                }
                out.push(']');
            }
            Self::Map(map) => {
                out.push('{');
                let borrowed = map.borrow();
                for (i, (k, v)) in borrowed.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(k);
                    out.push_str(": ");
                    v.write_display(out, depth + 1);
                }
                out.push('}');
            }
            Self::Closure(c) => out.push_str(&format!("<fn#{}>", c.func_idx)),
            Self::NativeFn(id) => out.push_str(&format!("<native:{}>", id.name())),
        }
    }

    /// Converts the value to a `serde_json::Value` (with cycle/depth protection).
    pub fn to_json(&self) -> serde_json::Value {
        self.to_json_depth(0)
    }

    fn to_json_depth(&self, depth: usize) -> serde_json::Value {
        if depth > MAX_VALUE_DEPTH {
            return serde_json::Value::String("<depth-limit>".to_string());
        }
        match self {
            Self::Null => serde_json::Value::Null,
            Self::Bool(b) => serde_json::Value::Bool(*b),
            Self::Int(n) => serde_json::Value::Number((*n).into()),
            Self::Float(f) => serde_json::Number::from_f64(*f)
                .map_or(serde_json::Value::Null, serde_json::Value::Number),
            Self::Str(s) => serde_json::Value::String((**s).clone()),
            Self::Array(a) => serde_json::Value::Array(
                a.borrow()
                    .iter()
                    .map(|v| v.to_json_depth(depth + 1))
                    .collect(),
            ),
            Self::Map(m) => {
                let mut obj = serde_json::Map::new();
                for (k, v) in m.borrow().iter() {
                    obj.insert(k.clone(), v.to_json_depth(depth + 1));
                }
                serde_json::Value::Object(obj)
            }
            Self::Closure(c) => serde_json::Value::String(format!("<fn#{}>", c.func_idx)),
            Self::NativeFn(id) => serde_json::Value::String(format!("<native:{}>", id.name())),
        }
    }

    /// Converts a `serde_json::Value` into a script [`Value`].
    pub fn from_json(val: &serde_json::Value) -> Self {
        match val {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(b) => Self::Bool(*b),
            serde_json::Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Self::Int(i)
                } else {
                    Self::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            serde_json::Value::String(s) => Self::str_val(s.clone()),
            serde_json::Value::Array(arr) => Self::array(arr.iter().map(Self::from_json).collect()),
            serde_json::Value::Object(obj) => {
                let mut map = BTreeMap::new();
                for (k, v) in obj {
                    map.insert(k.clone(), Self::from_json(v));
                }
                Self::map(map)
            }
        }
    }

    pub(crate) fn deep_eq(&self, other: &Self, depth: usize) -> bool {
        if depth > MAX_VALUE_DEPTH {
            return false;
        }
        match (self, other) {
            (Self::Null, Self::Null) => true,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::Int(a), Self::Int(b)) => a == b,
            (Self::Float(a), Self::Float(b)) => a == b,
            (Self::Int(a), Self::Float(b)) => (*a as f64) == *b,
            (Self::Float(a), Self::Int(b)) => *a == (*b as f64),
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Array(a), Self::Array(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let a = a.borrow();
                let b = b.borrow();
                a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x.deep_eq(y, depth + 1))
            }
            (Self::Map(a), Self::Map(b)) => {
                if Rc::ptr_eq(a, b) {
                    return true;
                }
                let a = a.borrow();
                let b = b.borrow();
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|((k1, v1), (k2, v2))| k1 == k2 && v1.deep_eq(v2, depth + 1))
            }
            (Self::Closure(a), Self::Closure(b)) => Rc::ptr_eq(a, b),
            (Self::NativeFn(a), Self::NativeFn(b)) => a == b,
            _ => false,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.deep_eq(other, 0)
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.display_string())
    }
}

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::str_val(v)
    }
}

impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::str_val(v)
    }
}

/// Host execution bridge passed to [`StdlibRegistry::invoke`].
pub struct HostContext<'a, 'doc> {
    doc: Option<&'a mut &'doc mut DocumentCore>,
    output: &'a mut Vec<String>,
    fuel_used: &'a mut u64,
    max_fuel: u64,
    max_memory_bytes: usize,
}

impl<'a, 'doc> HostContext<'a, 'doc> {
    pub fn doc(&self, span: Span) -> ScriptResult<&DocumentCore> {
        self.doc
            .as_deref()
            .map(|d| &**d)
            .ok_or_else(|| ScriptError::Runtime {
                message: "Document host function called without an attached DocumentCore"
                    .to_string(),
                span,
            })
    }

    pub fn doc_mut(&mut self, span: Span) -> ScriptResult<&mut DocumentCore> {
        self.doc
            .as_deref_mut()
            .map(|d| &mut **d)
            .ok_or_else(|| ScriptError::Runtime {
                message: "Document host function called without an attached DocumentCore"
                    .to_string(),
                span,
            })
    }

    pub fn consume_fuel(&mut self, cost: u64, span: Span) -> ScriptResult<()> {
        let next = self.fuel_used.saturating_add(cost);
        if next > self.max_fuel {
            *self.fuel_used = next;
            return Err(ScriptError::OutOfFuel {
                executed: next,
                limit: self.max_fuel,
                span,
            });
        }
        *self.fuel_used = next;
        Ok(())
    }

    pub fn check_alloc(&self, bytes: usize, span: Span) -> ScriptResult<()> {
        if bytes > self.max_memory_bytes {
            return Err(ScriptError::MemoryLimitExceeded {
                bytes,
                limit: self.max_memory_bytes,
                span,
            });
        }
        Ok(())
    }

    pub fn emit_output(&mut self, line: String) {
        self.output.push(line);
    }
}

#[derive(Debug, Clone)]
struct CallFrame {
    closure: Rc<ClosureObj>,
    ip: usize,
    base: usize,
}

/// Deterministic, sandboxed stack virtual machine for [`BytecodeChunk`].
pub struct HwpVm {
    limits: VmLimits,
    stack: Vec<Value>,
    frames: Vec<CallFrame>,
    globals: BTreeMap<String, Value>,
    open_upvalues: Vec<Rc<RefCell<UpvalueState>>>,
    output: Vec<String>,
    stats: VmStats,
    approx_live_bytes: usize,
}

impl Default for HwpVm {
    fn default() -> Self {
        Self::new()
    }
}

impl HwpVm {
    /// Creates a new sandboxed VM with default [`VmLimits`] and standard library bindings.
    pub fn new() -> Self {
        Self::with_limits(VmLimits::default())
    }

    /// Creates a new sandboxed VM with custom [`VmLimits`] and standard library bindings.
    pub fn with_limits(limits: VmLimits) -> Self {
        let mut globals = BTreeMap::new();
        StdlibRegistry::register_all(&mut globals);
        Self {
            limits,
            stack: Vec::with_capacity(64),
            frames: Vec::with_capacity(16),
            globals,
            open_upvalues: Vec::new(),
            output: Vec::new(),
            stats: VmStats::default(),
            approx_live_bytes: 0,
        }
    }

    pub fn limits(&self) -> VmLimits {
        self.limits
    }

    /// Injects or overwrites a global variable accessible to the script.
    pub fn set_global(&mut self, name: impl Into<String>, value: Value) {
        self.globals.insert(name.into(), value);
    }

    /// Looks up a global variable after execution.
    pub fn get_global(&self, name: &str) -> Option<&Value> {
        self.globals.get(name)
    }

    /// Executes `chunk` against an attached `&mut DocumentCore`.
    pub fn run(
        &mut self,
        chunk: &BytecodeChunk,
        mut doc: &mut DocumentCore,
    ) -> ScriptResult<ExecutionResult> {
        self.execute_inner(chunk, Some(&mut doc))
    }

    /// Executes `chunk` inside a single atomic `DocumentCore` transaction.
    /// If execution fails (including [`ScriptError::OutOfFuel`]), all document mutations are
    /// automatically rolled back with zero revision increment.
    pub fn run_transaction(
        &mut self,
        chunk: &BytecodeChunk,
        doc: &mut DocumentCore,
        label: impl Into<String>,
    ) -> ScriptResult<ExecutionResult> {
        doc.begin_transaction(label);
        let res = {
            let mut doc_ref = &mut *doc;
            self.execute_inner(chunk, Some(&mut doc_ref))
        };
        match res {
            Ok(ok) => {
                let _ = doc.commit_transaction();
                Ok(ok)
            }
            Err(err) => {
                let _ = doc.rollback_transaction();
                Err(err)
            }
        }
    }

    /// Executes `chunk` without an attached document (pure expression / Korean NLP / logic mode).
    pub fn run_standalone(&mut self, chunk: &BytecodeChunk) -> ScriptResult<ExecutionResult> {
        self.execute_inner(chunk, None)
    }

    fn execute_inner(
        &mut self,
        chunk: &BytecodeChunk,
        mut doc: Option<&mut &mut DocumentCore>,
    ) -> ScriptResult<ExecutionResult> {
        self.stack.clear();
        self.frames.clear();
        self.open_upvalues.clear();
        self.output.clear();
        self.stats = VmStats::default();
        self.approx_live_bytes = self.recompute_live_memory();
        self.stats.peak_memory_bytes = self.approx_live_bytes;

        if (chunk.entry as usize) >= chunk.functions.len() {
            return Err(ScriptError::Runtime {
                message: "Invalid bytecode entry function index".to_string(),
                span: Span::default(),
            });
        }

        let entry_closure = Rc::new(ClosureObj {
            func_idx: chunk.entry,
            upvalues: Vec::new(),
        });
        self.push_value(Value::Closure(Rc::clone(&entry_closure)), Span::default())?;
        self.frames.push(CallFrame {
            closure: entry_closure,
            ip: 0,
            base: 0,
        });
        self.stats.peak_call_depth = 1;

        loop {
            let (func_idx, ip, frame_base) = {
                let f = self.frames.last().ok_or_else(|| ScriptError::Runtime {
                    message: "No active call frame".to_string(),
                    span: Span::default(),
                })?;
                (f.closure.func_idx as usize, f.ip, f.base)
            };
            let proto = &chunk.functions[func_idx];
            if ip >= proto.code.len() {
                // Implicit end of function
                let result = Value::Null;
                self.close_upvalues(frame_base);
                self.frames.pop();
                self.stack.truncate(frame_base);
                if self.frames.is_empty() {
                    return Ok(ExecutionResult {
                        value: result,
                        output: std::mem::take(&mut self.output),
                        stats: self.stats,
                    });
                }
                self.push_value(result, Span::default())?;
                continue;
            }

            let op = proto.code[ip];
            let span = proto.spans.get(ip).copied().unwrap_or_default();
            let active_frame = self.frames.last_mut().ok_or_else(|| ScriptError::Runtime {
                message: "No active call frame".to_string(),
                span,
            })?;
            active_frame.ip = ip + 1;

            // Enforce hard fuel limit on every single bytecode instruction.
            self.consume_fuel(1, span)?;

            match op {
                OpCode::Const(idx) => {
                    let c =
                        chunk
                            .constants
                            .get(idx as usize)
                            .ok_or_else(|| ScriptError::Runtime {
                                message: format!("Invalid constant index {idx}"),
                                span,
                            })?;
                    let val = match c {
                        Constant::Int(n) => Value::Int(*n),
                        Constant::Float(f) => Value::Float(*f),
                        Constant::Str(s) => Value::str_val(s.clone()),
                    };
                    if let Value::Str(ref s) = val {
                        self.charge_memory(s.len() + VALUE_SLOT_BYTES, span)?;
                    }
                    self.push_value(val, span)?;
                }
                OpCode::Null => self.push_value(Value::Null, span)?,
                OpCode::True => self.push_value(Value::Bool(true), span)?,
                OpCode::False => self.push_value(Value::Bool(false), span)?,

                OpCode::Pop => {
                    self.pop_value(span)?;
                }
                OpCode::Dup => {
                    let top = self.peek_value(0, span)?.clone();
                    self.push_value(top, span)?;
                }
                OpCode::Dup2 => {
                    let b = self.peek_value(0, span)?.clone();
                    let a = self.peek_value(1, span)?.clone();
                    self.push_value(a, span)?;
                    self.push_value(b, span)?;
                }

                OpCode::GetLocal(slot) => {
                    let abs = frame_base + slot as usize;
                    let val = self
                        .stack
                        .get(abs)
                        .ok_or_else(|| ScriptError::Runtime {
                            message: format!("Invalid local slot {slot}"),
                            span,
                        })?
                        .clone();
                    self.push_value(val, span)?;
                }
                OpCode::SetLocal(slot) => {
                    let abs = frame_base + slot as usize;
                    let val = self.peek_value(0, span)?.clone();
                    if abs >= self.stack.len() {
                        return Err(ScriptError::Runtime {
                            message: format!("Invalid local slot {slot}"),
                            span,
                        });
                    }
                    self.stack[abs] = val;
                }
                OpCode::GetUpvalue(uv_idx) => {
                    let uv = self
                        .frames
                        .last()
                        .ok_or_else(|| ScriptError::Runtime {
                            message: "No active call frame".to_string(),
                            span,
                        })?
                        .closure
                        .upvalues
                        .get(uv_idx as usize)
                        .ok_or_else(|| ScriptError::Runtime {
                            message: format!("Invalid upvalue index {uv_idx}"),
                            span,
                        })?
                        .clone();
                    let val = match &*uv.borrow() {
                        UpvalueState::Open(slot) => self.stack[*slot].clone(),
                        UpvalueState::Closed(v) => v.clone(),
                    };
                    self.push_value(val, span)?;
                }
                OpCode::SetUpvalue(uv_idx) => {
                    let val = self.peek_value(0, span)?.clone();
                    let uv = self
                        .frames
                        .last()
                        .ok_or_else(|| ScriptError::Runtime {
                            message: "No active call frame".to_string(),
                            span,
                        })?
                        .closure
                        .upvalues
                        .get(uv_idx as usize)
                        .ok_or_else(|| ScriptError::Runtime {
                            message: format!("Invalid upvalue index {uv_idx}"),
                            span,
                        })?
                        .clone();
                    let mut borrowed = uv.borrow_mut();
                    match &mut *borrowed {
                        UpvalueState::Open(slot) => {
                            self.stack[*slot] = val;
                        }
                        UpvalueState::Closed(slot_val) => {
                            *slot_val = val;
                        }
                    }
                }
                OpCode::CloseUpvalue => {
                    let top_slot = self.stack.len().saturating_sub(1);
                    self.close_upvalues(top_slot);
                    self.pop_value(span)?;
                }
                OpCode::GetGlobal(name_idx) => {
                    let name = const_str(chunk, name_idx, span)?;
                    let val = self.globals.get(name).cloned().ok_or_else(|| {
                        ScriptError::UndefinedVariable {
                            name: name.to_string(),
                            span,
                        }
                    })?;
                    self.push_value(val, span)?;
                }
                OpCode::DefineGlobal(name_idx) => {
                    let name = const_str(chunk, name_idx, span)?.to_string();
                    let val = self.pop_value(span)?;
                    self.globals.insert(name, val);
                }
                OpCode::SetGlobal(name_idx) => {
                    let name = const_str(chunk, name_idx, span)?;
                    if !self.globals.contains_key(name) {
                        return Err(ScriptError::UndefinedVariable {
                            name: name.to_string(),
                            span,
                        });
                    }
                    let val = self.peek_value(0, span)?.clone();
                    self.globals.insert(name.to_string(), val);
                }

                OpCode::BuildArray(count) => {
                    let n = count as usize;
                    self.charge_memory(VALUE_SLOT_BYTES + n * VALUE_SLOT_BYTES, span)?;
                    let start =
                        self.stack
                            .len()
                            .checked_sub(n)
                            .ok_or_else(|| ScriptError::Runtime {
                                message: "Stack underflow building array".to_string(),
                                span,
                            })?;
                    let items: Vec<Value> = self.stack.drain(start..).collect();
                    self.push_value(Value::array(items), span)?;
                }
                OpCode::BuildMap(count) => {
                    let n = count as usize;
                    self.charge_memory(MAP_ENTRY_OVERHEAD + n * MAP_ENTRY_OVERHEAD, span)?;
                    let start = self.stack.len().checked_sub(n * 2).ok_or_else(|| {
                        ScriptError::Runtime {
                            message: "Stack underflow building map".to_string(),
                            span,
                        }
                    })?;
                    let drained: Vec<Value> = self.stack.drain(start..).collect();
                    let mut map = BTreeMap::new();
                    let mut iter = drained.into_iter();
                    while let (Some(k), Some(v)) = (iter.next(), iter.next()) {
                        let key = match k {
                            Value::Str(s) => (*s).clone(),
                            other => other.display_string(),
                        };
                        map.insert(key, v);
                    }
                    self.push_value(Value::map(map), span)?;
                }
                OpCode::GetIndex => {
                    let index = self.pop_value(span)?;
                    let object = self.pop_value(span)?;
                    let val = eval_get_index(&object, &index, span)?;
                    self.push_value(val, span)?;
                }
                OpCode::SetIndex => {
                    let value = self.pop_value(span)?;
                    let index = self.pop_value(span)?;
                    let object = self.pop_value(span)?;
                    let extra_bytes = eval_set_index(&object, &index, value.clone(), span)?;
                    if extra_bytes > 0 {
                        self.charge_memory(extra_bytes, span)?;
                    }
                    self.push_value(value, span)?;
                }
                OpCode::ConcatStr(count) => {
                    let n = count as usize;
                    let start =
                        self.stack
                            .len()
                            .checked_sub(n)
                            .ok_or_else(|| ScriptError::Runtime {
                                message: "Stack underflow concatenating interpolated string"
                                    .to_string(),
                                span,
                            })?;
                    let parts: Vec<Value> = self.stack.drain(start..).collect();
                    let mut out = String::new();
                    for part in parts {
                        let s = part.display_string();
                        let next_len = out.len().saturating_add(s.len());
                        if next_len > self.limits.max_memory_bytes {
                            return Err(ScriptError::MemoryLimitExceeded {
                                bytes: next_len,
                                limit: self.limits.max_memory_bytes,
                                span,
                            });
                        }
                        out.push_str(&s);
                    }
                    self.charge_memory(out.len() + VALUE_SLOT_BYTES, span)?;
                    self.push_value(Value::str_val(out), span)?;
                }

                OpCode::Add => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    let res = self.eval_add(lhs, rhs, span)?;
                    self.push_value(res, span)?;
                }
                OpCode::Sub => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    let res = eval_sub(lhs, rhs, span)?;
                    self.push_value(res, span)?;
                }
                OpCode::Mul => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    let res = eval_mul(lhs, rhs, span)?;
                    self.push_value(res, span)?;
                }
                OpCode::Div => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    let res = eval_div(lhs, rhs, span)?;
                    self.push_value(res, span)?;
                }
                OpCode::Mod => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    let res = eval_mod(lhs, rhs, span)?;
                    self.push_value(res, span)?;
                }
                OpCode::Neg => {
                    let v = self.pop_value(span)?;
                    let res = match v {
                        Value::Int(n) => {
                            let neg = n.checked_neg().ok_or_else(|| ScriptError::Runtime {
                                message: "Integer negation overflow".to_string(),
                                span,
                            })?;
                            Value::Int(neg)
                        }
                        Value::Float(f) => Value::Float(-f),
                        other => {
                            return Err(ScriptError::TypeError {
                                message: format!(
                                    "Cannot negate value of type {}",
                                    other.type_name()
                                ),
                                span,
                            });
                        }
                    };
                    self.push_value(res, span)?;
                }
                OpCode::Pos => {
                    let v = self.pop_value(span)?;
                    match v {
                        Value::Int(_) | Value::Float(_) => self.push_value(v, span)?,
                        other => {
                            return Err(ScriptError::TypeError {
                                message: format!(
                                    "Unary '+' requires number, got {}",
                                    other.type_name()
                                ),
                                span,
                            });
                        }
                    }
                }
                OpCode::Not => {
                    let v = self.pop_value(span)?;
                    self.push_value(Value::Bool(!v.is_truthy()), span)?;
                }
                OpCode::Eq => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    self.push_value(Value::Bool(lhs == rhs), span)?;
                }
                OpCode::Ne => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    self.push_value(Value::Bool(lhs != rhs), span)?;
                }
                OpCode::Lt | OpCode::Le | OpCode::Gt | OpCode::Ge => {
                    let rhs = self.pop_value(span)?;
                    let lhs = self.pop_value(span)?;
                    let cmp = eval_compare(&lhs, &rhs, op, span)?;
                    self.push_value(Value::Bool(cmp), span)?;
                }

                OpCode::Jump(rel) => {
                    self.jump_relative(rel, span)?;
                }
                OpCode::JumpIfFalse(rel) => {
                    let cond = self.pop_value(span)?;
                    if !cond.is_truthy() {
                        self.jump_relative(rel, span)?;
                    }
                }
                OpCode::JumpIfFalsePeek(rel) => {
                    let cond = self.peek_value(0, span)?;
                    if !cond.is_truthy() {
                        self.jump_relative(rel, span)?;
                    }
                }
                OpCode::JumpIfTruePeek(rel) => {
                    let cond = self.peek_value(0, span)?;
                    if cond.is_truthy() {
                        self.jump_relative(rel, span)?;
                    }
                }

                OpCode::MakeIter => {
                    let iterable = self.pop_value(span)?;
                    let items = match iterable {
                        Value::Array(arr) => arr.borrow().clone(),
                        Value::Str(s) => s.chars().map(|c| Value::str_val(c.to_string())).collect(),
                        Value::Map(m) => m
                            .borrow()
                            .keys()
                            .map(|k| Value::str_val(k.clone()))
                            .collect(),
                        other => {
                            return Err(ScriptError::TypeError {
                                message: format!(
                                    "Cannot iterate over value of type {}",
                                    other.type_name()
                                ),
                                span,
                            });
                        }
                    };
                    self.charge_memory(VALUE_SLOT_BYTES + items.len() * VALUE_SLOT_BYTES, span)?;
                    self.push_value(Value::array(items), span)?;
                }
                OpCode::IterNext {
                    items_slot,
                    idx_slot,
                    jump_if_done,
                } => {
                    let items_abs = frame_base + items_slot as usize;
                    let idx_abs = frame_base + idx_slot as usize;
                    let cur_idx = match self.stack.get(idx_abs) {
                        Some(Value::Int(i)) => *i as usize,
                        _ => {
                            return Err(ScriptError::Runtime {
                                message: "Corrupted iterator index".to_string(),
                                span,
                            });
                        }
                    };
                    let next_item = match self.stack.get(items_abs) {
                        Some(Value::Array(arr)) => arr.borrow().get(cur_idx).cloned(),
                        _ => {
                            return Err(ScriptError::Runtime {
                                message: "Corrupted iterator collection".to_string(),
                                span,
                            });
                        }
                    };
                    if let Some(item) = next_item {
                        self.stack[idx_abs] = Value::Int((cur_idx + 1) as i64);
                        self.push_value(item, span)?;
                    } else {
                        self.jump_relative(jump_if_done, span)?;
                    }
                }

                OpCode::MakeClosure(target_fn_idx) => {
                    let target_proto =
                        chunk.functions.get(target_fn_idx as usize).ok_or_else(|| {
                            ScriptError::Runtime {
                                message: format!("Invalid function index {target_fn_idx}"),
                                span,
                            }
                        })?;
                    let enclosing_upvalues = self
                        .frames
                        .last()
                        .ok_or_else(|| ScriptError::Runtime {
                            message: "No active call frame".to_string(),
                            span,
                        })?
                        .closure
                        .upvalues
                        .clone();
                    let mut captured = Vec::with_capacity(target_proto.upvalues.len());
                    for uv_desc in &target_proto.upvalues {
                        if uv_desc.is_local {
                            let abs_slot = frame_base + uv_desc.index as usize;
                            captured.push(self.capture_upvalue(abs_slot));
                        } else {
                            let parent_uv = enclosing_upvalues
                                .get(uv_desc.index as usize)
                                .ok_or_else(|| ScriptError::Runtime {
                                    message: "Invalid enclosing upvalue reference".to_string(),
                                    span,
                                })?
                                .clone();
                            captured.push(parent_uv);
                        }
                    }
                    self.charge_memory(VALUE_SLOT_BYTES + captured.len() * VALUE_SLOT_BYTES, span)?;
                    let closure = Rc::new(ClosureObj {
                        func_idx: target_fn_idx,
                        upvalues: captured,
                    });
                    self.push_value(Value::Closure(closure), span)?;
                }

                OpCode::Call(argc) => {
                    let argc_usize = argc as usize;
                    let callee_slot =
                        self.stack
                            .len()
                            .checked_sub(argc_usize + 1)
                            .ok_or_else(|| ScriptError::Runtime {
                                message: "Stack underflow on function call".to_string(),
                                span,
                            })?;
                    let callee = self.stack[callee_slot].clone();
                    match callee {
                        Value::Closure(closure) => {
                            let target_proto = &chunk.functions[closure.func_idx as usize];
                            if target_proto.arity != argc {
                                return Err(ScriptError::ArityMismatch {
                                    name: target_proto.name.clone(),
                                    expected: target_proto.arity.to_string(),
                                    got: argc_usize,
                                    span,
                                });
                            }
                            if self.frames.len() >= self.limits.max_call_depth {
                                return Err(ScriptError::CallDepthExceeded {
                                    depth: self.frames.len() + 1,
                                    limit: self.limits.max_call_depth,
                                    span,
                                });
                            }
                            self.frames.push(CallFrame {
                                closure,
                                ip: 0,
                                base: callee_slot,
                            });
                            if self.frames.len() > self.stats.peak_call_depth {
                                self.stats.peak_call_depth = self.frames.len();
                            }
                        }
                        Value::NativeFn(id) => {
                            let args: Vec<Value> = self.stack.drain(callee_slot + 1..).collect();
                            self.stack.pop(); // pop callee
                            let result = {
                                let mut ctx = HostContext {
                                    doc: doc.as_deref_mut(),
                                    output: &mut self.output,
                                    fuel_used: &mut self.stats.fuel_used,
                                    max_fuel: self.limits.max_fuel,
                                    max_memory_bytes: self.limits.max_memory_bytes,
                                };
                                StdlibRegistry::invoke(id, &args, &mut ctx, span)?
                            };
                            let extra = estimate_single_value_bytes(&result);
                            if extra > 0 {
                                self.charge_memory(extra, span)?;
                            }
                            self.push_value(result, span)?;
                        }
                        other => {
                            return Err(ScriptError::TypeError {
                                message: format!(
                                    "Value of type {} is not callable",
                                    other.type_name()
                                ),
                                span,
                            });
                        }
                    }
                }

                OpCode::Return => {
                    let result = self.pop_value(span)?;
                    self.close_upvalues(frame_base);
                    self.frames.pop();
                    self.stack.truncate(frame_base);
                    if self.frames.is_empty() {
                        return Ok(ExecutionResult {
                            value: result,
                            output: std::mem::take(&mut self.output),
                            stats: self.stats,
                        });
                    }
                    self.push_value(result, span)?;
                }
            }
        }
    }

    fn consume_fuel(&mut self, cost: u64, span: Span) -> ScriptResult<()> {
        let next = self.stats.fuel_used.saturating_add(cost);
        if next > self.limits.max_fuel {
            self.stats.fuel_used = next;
            return Err(ScriptError::OutOfFuel {
                executed: next,
                limit: self.limits.max_fuel,
                span,
            });
        }
        self.stats.fuel_used = next;
        Ok(())
    }

    fn push_value(&mut self, val: Value, span: Span) -> ScriptResult<()> {
        if self.stack.len() >= self.limits.max_stack_depth {
            return Err(ScriptError::StackOverflow {
                depth: self.stack.len() + 1,
                limit: self.limits.max_stack_depth,
                span,
            });
        }
        self.stack.push(val);
        if self.stack.len() > self.stats.peak_stack_depth {
            self.stats.peak_stack_depth = self.stack.len();
        }
        Ok(())
    }

    fn pop_value(&mut self, span: Span) -> ScriptResult<Value> {
        self.stack.pop().ok_or_else(|| ScriptError::Runtime {
            message: "VM stack underflow".to_string(),
            span,
        })
    }

    fn peek_value(&self, distance: usize, span: Span) -> ScriptResult<&Value> {
        let idx =
            self.stack
                .len()
                .checked_sub(1 + distance)
                .ok_or_else(|| ScriptError::Runtime {
                    message: "VM stack underflow".to_string(),
                    span,
                })?;
        Ok(&self.stack[idx])
    }

    fn jump_relative(&mut self, rel: i32, span: Span) -> ScriptResult<()> {
        let f = self.frames.last_mut().ok_or_else(|| ScriptError::Runtime {
            message: "No active call frame".to_string(),
            span,
        })?;
        let next = (f.ip as isize) + (rel as isize);
        if next < 0 {
            return Err(ScriptError::Runtime {
                message: "Bytecode jump before start of function".to_string(),
                span,
            });
        }
        f.ip = next as usize;
        Ok(())
    }

    fn capture_upvalue(&mut self, abs_slot: usize) -> Rc<RefCell<UpvalueState>> {
        for uv in &self.open_upvalues {
            if let UpvalueState::Open(s) = *uv.borrow()
                && s == abs_slot
            {
                return Rc::clone(uv);
            }
        }
        let uv = Rc::new(RefCell::new(UpvalueState::Open(abs_slot)));
        self.open_upvalues.push(Rc::clone(&uv));
        uv
    }

    fn close_upvalues(&mut self, min_slot: usize) {
        let mut keep = Vec::with_capacity(self.open_upvalues.len());
        for uv in self.open_upvalues.drain(..) {
            let slot_opt = match *uv.borrow() {
                UpvalueState::Open(slot) if slot >= min_slot => Some(slot),
                _ => None,
            };
            if let Some(slot) = slot_opt {
                let val = self.stack.get(slot).cloned().unwrap_or(Value::Null);
                *uv.borrow_mut() = UpvalueState::Closed(val);
            } else {
                keep.push(uv);
            }
        }
        self.open_upvalues = keep;
    }

    fn charge_memory(&mut self, delta: usize, span: Span) -> ScriptResult<()> {
        if delta > self.limits.max_memory_bytes {
            return Err(ScriptError::MemoryLimitExceeded {
                bytes: delta,
                limit: self.limits.max_memory_bytes,
                span,
            });
        }
        self.approx_live_bytes = self.approx_live_bytes.saturating_add(delta);
        if self.approx_live_bytes > self.limits.max_memory_bytes {
            // Recompute exact live retained memory (ignoring dead temporaries).
            let exact = self.recompute_live_memory().saturating_add(delta);
            self.approx_live_bytes = exact;
            if exact > self.stats.peak_memory_bytes {
                self.stats.peak_memory_bytes = exact;
            }
            if exact > self.limits.max_memory_bytes {
                return Err(ScriptError::MemoryLimitExceeded {
                    bytes: exact,
                    limit: self.limits.max_memory_bytes,
                    span,
                });
            }
        } else if self.approx_live_bytes > self.stats.peak_memory_bytes {
            self.stats.peak_memory_bytes = self.approx_live_bytes;
        }
        Ok(())
    }

    fn recompute_live_memory(&self) -> usize {
        let mut visited = HashSet::new();
        let mut total = self.stack.len() * VALUE_SLOT_BYTES;
        for v in &self.stack {
            total = total.saturating_add(measure_value_bytes(v, &mut visited, 0));
        }
        for (k, v) in &self.globals {
            if matches!(v, Value::NativeFn(_)) {
                continue;
            }
            total = total.saturating_add(k.len() + MAP_ENTRY_OVERHEAD);
            total = total.saturating_add(measure_value_bytes(v, &mut visited, 0));
        }
        for uv in &self.open_upvalues {
            if let UpvalueState::Closed(ref v) = *uv.borrow() {
                total = total.saturating_add(measure_value_bytes(v, &mut visited, 0));
            }
        }
        total
    }

    fn eval_add(&mut self, lhs: Value, rhs: Value, span: Span) -> ScriptResult<Value> {
        match (lhs, rhs) {
            (Value::Int(a), Value::Int(b)) => {
                a.checked_add(b)
                    .map(Value::Int)
                    .ok_or_else(|| ScriptError::Runtime {
                        message: "Integer addition overflow".to_string(),
                        span,
                    })
            }
            (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a + b)),
            (Value::Int(a), Value::Float(b)) => Ok(Value::Float((a as f64) + b)),
            (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a + (b as f64))),
            (Value::Str(a), Value::Str(b)) => {
                let new_len = a.len().saturating_add(b.len());
                if new_len > self.limits.max_memory_bytes {
                    return Err(ScriptError::MemoryLimitExceeded {
                        bytes: new_len,
                        limit: self.limits.max_memory_bytes,
                        span,
                    });
                }
                self.charge_memory(new_len + VALUE_SLOT_BYTES, span)?;
                let mut out = String::with_capacity(new_len);
                out.push_str(&a);
                out.push_str(&b);
                Ok(Value::str_val(out))
            }
            (Value::Str(a), other) => {
                let b = other.display_string();
                let new_len = a.len().saturating_add(b.len());
                if new_len > self.limits.max_memory_bytes {
                    return Err(ScriptError::MemoryLimitExceeded {
                        bytes: new_len,
                        limit: self.limits.max_memory_bytes,
                        span,
                    });
                }
                self.charge_memory(new_len + VALUE_SLOT_BYTES, span)?;
                let mut out = String::with_capacity(new_len);
                out.push_str(&a);
                out.push_str(&b);
                Ok(Value::str_val(out))
            }
            (other, Value::Str(b)) => {
                let a = other.display_string();
                let new_len = a.len().saturating_add(b.len());
                if new_len > self.limits.max_memory_bytes {
                    return Err(ScriptError::MemoryLimitExceeded {
                        bytes: new_len,
                        limit: self.limits.max_memory_bytes,
                        span,
                    });
                }
                self.charge_memory(new_len + VALUE_SLOT_BYTES, span)?;
                let mut out = String::with_capacity(new_len);
                out.push_str(&a);
                out.push_str(&b);
                Ok(Value::str_val(out))
            }
            (a, b) => Err(ScriptError::TypeError {
                message: format!("Cannot add {} and {}", a.type_name(), b.type_name()),
                span,
            }),
        }
    }
}

fn const_str(chunk: &BytecodeChunk, idx: u32, span: Span) -> ScriptResult<&str> {
    match chunk.constants.get(idx as usize) {
        Some(Constant::Str(s)) => Ok(s.as_str()),
        _ => Err(ScriptError::Runtime {
            message: format!("Expected string constant at index {idx}"),
            span,
        }),
    }
}

fn eval_sub(lhs: Value, rhs: Value, span: Span) -> ScriptResult<Value> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => {
            a.checked_sub(b)
                .map(Value::Int)
                .ok_or_else(|| ScriptError::Runtime {
                    message: "Integer subtraction overflow".to_string(),
                    span,
                })
        }
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a - b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float((a as f64) - b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a - (b as f64))),
        (a, b) => Err(ScriptError::TypeError {
            message: format!("Cannot subtract {} and {}", a.type_name(), b.type_name()),
            span,
        }),
    }
}

fn eval_mul(lhs: Value, rhs: Value, span: Span) -> ScriptResult<Value> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => {
            a.checked_mul(b)
                .map(Value::Int)
                .ok_or_else(|| ScriptError::Runtime {
                    message: "Integer multiplication overflow".to_string(),
                    span,
                })
        }
        (Value::Float(a), Value::Float(b)) => Ok(Value::Float(a * b)),
        (Value::Int(a), Value::Float(b)) => Ok(Value::Float((a as f64) * b)),
        (Value::Float(a), Value::Int(b)) => Ok(Value::Float(a * (b as f64))),
        (a, b) => Err(ScriptError::TypeError {
            message: format!("Cannot multiply {} and {}", a.type_name(), b.type_name()),
            span,
        }),
    }
}

fn eval_div(lhs: Value, rhs: Value, span: Span) -> ScriptResult<Value> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => {
            if b == 0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            a.checked_div(b)
                .map(Value::Int)
                .ok_or_else(|| ScriptError::Runtime {
                    message: "Integer division overflow".to_string(),
                    span,
                })
        }
        (Value::Float(a), Value::Float(b)) => {
            if b == 0.0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            Ok(Value::Float(a / b))
        }
        (Value::Int(a), Value::Float(b)) => {
            if b == 0.0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            Ok(Value::Float((a as f64) / b))
        }
        (Value::Float(a), Value::Int(b)) => {
            if b == 0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            Ok(Value::Float(a / (b as f64)))
        }
        (a, b) => Err(ScriptError::TypeError {
            message: format!("Cannot divide {} by {}", a.type_name(), b.type_name()),
            span,
        }),
    }
}

fn eval_mod(lhs: Value, rhs: Value, span: Span) -> ScriptResult<Value> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => {
            if b == 0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            a.checked_rem(b)
                .map(Value::Int)
                .ok_or_else(|| ScriptError::Runtime {
                    message: "Integer remainder overflow".to_string(),
                    span,
                })
        }
        (Value::Float(a), Value::Float(b)) => {
            if b == 0.0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            Ok(Value::Float(a % b))
        }
        (Value::Int(a), Value::Float(b)) => {
            if b == 0.0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            Ok(Value::Float((a as f64) % b))
        }
        (Value::Float(a), Value::Int(b)) => {
            if b == 0 {
                return Err(ScriptError::DivisionByZero { span });
            }
            Ok(Value::Float(a % (b as f64)))
        }
        (a, b) => Err(ScriptError::TypeError {
            message: format!(
                "Cannot compute modulo of {} and {}",
                a.type_name(),
                b.type_name()
            ),
            span,
        }),
    }
}

fn eval_compare(lhs: &Value, rhs: &Value, op: OpCode, span: Span) -> ScriptResult<bool> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Ok(match op {
            OpCode::Lt => a < b,
            OpCode::Le => a <= b,
            OpCode::Gt => a > b,
            OpCode::Ge => a >= b,
            _ => unreachable!(),
        }),
        (Value::Float(a), Value::Float(b)) => Ok(compare_f64(*a, *b, op)),
        (Value::Int(a), Value::Float(b)) => Ok(compare_f64(*a as f64, *b, op)),
        (Value::Float(a), Value::Int(b)) => Ok(compare_f64(*a, *b as f64, op)),
        (Value::Str(a), Value::Str(b)) => Ok(match op {
            OpCode::Lt => a < b,
            OpCode::Le => a <= b,
            OpCode::Gt => a > b,
            OpCode::Ge => a >= b,
            _ => unreachable!(),
        }),
        (a, b) => Err(ScriptError::TypeError {
            message: format!("Cannot compare {} and {}", a.type_name(), b.type_name()),
            span,
        }),
    }
}

fn compare_f64(a: f64, b: f64, op: OpCode) -> bool {
    match op {
        OpCode::Lt => a < b,
        OpCode::Le => a <= b,
        OpCode::Gt => a > b,
        OpCode::Ge => a >= b,
        _ => unreachable!(),
    }
}

fn resolve_seq_index(index: i64, len: usize, span: Span) -> ScriptResult<usize> {
    let resolved = if index < 0 {
        (len as i64) + index
    } else {
        index
    };
    if resolved < 0 || (resolved as usize) >= len {
        return Err(ScriptError::IndexOutOfBounds { index, len, span });
    }
    Ok(resolved as usize)
}

fn eval_get_index(object: &Value, index: &Value, span: Span) -> ScriptResult<Value> {
    match object {
        Value::Array(arr) => {
            let idx = index.as_int().ok_or_else(|| ScriptError::TypeError {
                message: format!("Array index must be int, got {}", index.type_name()),
                span,
            })?;
            let borrowed = arr.borrow();
            let pos = resolve_seq_index(idx, borrowed.len(), span)?;
            Ok(borrowed[pos].clone())
        }
        Value::Map(map) => {
            let key = match index {
                Value::Str(s) => s.as_str(),
                other => {
                    return Err(ScriptError::TypeError {
                        message: format!("Map key must be string, got {}", other.type_name()),
                        span,
                    });
                }
            };
            Ok(map.borrow().get(key).cloned().unwrap_or(Value::Null))
        }
        Value::Str(s) => {
            let idx = index.as_int().ok_or_else(|| ScriptError::TypeError {
                message: format!("String index must be int, got {}", index.type_name()),
                span,
            })?;
            let chars: Vec<char> = s.chars().collect();
            let pos = resolve_seq_index(idx, chars.len(), span)?;
            Ok(Value::str_val(chars[pos].to_string()))
        }
        other => Err(ScriptError::TypeError {
            message: format!("Cannot index into value of type {}", other.type_name()),
            span,
        }),
    }
}

fn eval_set_index(object: &Value, index: &Value, value: Value, span: Span) -> ScriptResult<usize> {
    match object {
        Value::Array(arr) => {
            let idx = index.as_int().ok_or_else(|| ScriptError::TypeError {
                message: format!("Array index must be int, got {}", index.type_name()),
                span,
            })?;
            let mut borrowed = arr.borrow_mut();
            let pos = resolve_seq_index(idx, borrowed.len(), span)?;
            borrowed[pos] = value;
            Ok(0)
        }
        Value::Map(map) => {
            let key = match index {
                Value::Str(s) => (**s).clone(),
                other => {
                    return Err(ScriptError::TypeError {
                        message: format!("Map key must be string, got {}", other.type_name()),
                        span,
                    });
                }
            };
            let mut borrowed = map.borrow_mut();
            let added = if borrowed.contains_key(&key) {
                0
            } else {
                key.len() + MAP_ENTRY_OVERHEAD
            };
            borrowed.insert(key, value);
            Ok(added)
        }
        other => Err(ScriptError::TypeError {
            message: format!("Cannot assign index on value of type {}", other.type_name()),
            span,
        }),
    }
}

fn estimate_single_value_bytes(val: &Value) -> usize {
    let mut visited = HashSet::new();
    measure_value_bytes(val, &mut visited, 0)
}

fn measure_value_bytes(val: &Value, visited: &mut HashSet<usize>, depth: usize) -> usize {
    if depth > MAX_VALUE_DEPTH {
        return 0;
    }
    match val {
        Value::Null | Value::Bool(_) | Value::Int(_) | Value::Float(_) | Value::NativeFn(_) => 0,
        Value::Str(s) => {
            let ptr = Rc::as_ptr(s) as usize;
            if visited.insert(ptr) {
                s.len() + VALUE_SLOT_BYTES
            } else {
                0
            }
        }
        Value::Array(arr) => {
            let ptr = Rc::as_ptr(arr) as usize;
            if !visited.insert(ptr) {
                return 0;
            }
            let borrowed = arr.borrow();
            let mut sum = VALUE_SLOT_BYTES + borrowed.len() * VALUE_SLOT_BYTES;
            for item in borrowed.iter() {
                sum = sum.saturating_add(measure_value_bytes(item, visited, depth + 1));
            }
            sum
        }
        Value::Map(map) => {
            let ptr = Rc::as_ptr(map) as usize;
            if !visited.insert(ptr) {
                return 0;
            }
            let borrowed = map.borrow();
            let mut sum = MAP_ENTRY_OVERHEAD;
            for (k, v) in borrowed.iter() {
                sum = sum.saturating_add(k.len() + MAP_ENTRY_OVERHEAD);
                sum = sum.saturating_add(measure_value_bytes(v, visited, depth + 1));
            }
            sum
        }
        Value::Closure(c) => {
            let ptr = Rc::as_ptr(c) as usize;
            if !visited.insert(ptr) {
                return 0;
            }
            let mut sum = VALUE_SLOT_BYTES + c.upvalues.len() * VALUE_SLOT_BYTES;
            for uv in &c.upvalues {
                if let UpvalueState::Closed(ref v) = *uv.borrow() {
                    sum = sum.saturating_add(measure_value_bytes(v, visited, depth + 1));
                }
            }
            sum
        }
    }
}
