//! The code object that `compile()` gives and `eval()` / `exec()` take.

use std::{
    collections::hash_map::DefaultHasher,
    fmt::Write,
    hash::{Hash, Hasher},
};

use crate::{
    bytecode::VM,
    exception_private::RunResult,
    hash::HashValue,
    heap::{HeapData, HeapId, HeapItem, HeapObjectRead},
    types::{LazyHeapSet, PyTrait, Type, TypeRef},
    value::Value,
};

/// The mode a code object was compiled in, which decides how its source parses.
///
/// `'single'` is not here: it would have to echo the value of an expression
/// statement through `sys.displayhook`, which Monty does not have, so
/// `compile()` refuses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum CodeMode {
    /// `'exec'`: the source is a module body.
    Exec,
    /// `'eval'`: the source is one expression.
    Eval,
}

/// A compiled code object.
///
/// Monty compiles a snippet against the namespace that it runs in, and only
/// `eval()` / `exec()` know that namespace, so a code object carries no
/// bytecode. It carries the source that `compile()` parsed, the file name and
/// the mode, and the source compiles again where it runs. A syntax error still
/// reaches the caller of `compile()`. See `limitations/eval_exec.md`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Code {
    source: Box<str>,
    filename: Box<str>,
    mode: CodeMode,
    /// Whether `compile()` was given `ast.PyCF_ALLOW_TOP_LEVEL_AWAIT`.
    top_level_await: bool,
}

impl Code {
    /// Creates a code object over source that `compile()` has already parsed.
    #[must_use]
    pub fn new(source: Box<str>, filename: Box<str>, mode: CodeMode, top_level_await: bool) -> Self {
        Self {
            source,
            filename,
            mode,
            top_level_await,
        }
    }

    /// Whether the body may await at its top level, so that running one that does gives a
    /// coroutine.
    #[must_use]
    pub fn top_level_await(&self) -> bool {
        self.top_level_await
    }

    /// The source this code object runs.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The file name that `compile()` was given.
    #[must_use]
    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// The mode this code object was compiled in.
    #[must_use]
    pub fn mode(&self) -> CodeMode {
        self.mode
    }
}

impl<'h> PyTrait<'h> for HeapObjectRead<'h, Code> {
    fn py_type(&self, _vm: &VM<'h>) -> TypeRef {
        Type::Code.into()
    }

    /// Two code objects are equal when they run the same source in the same
    /// mode. CPython compares the compiled code, which also ignores the file
    /// name; see `limitations/eval_exec.md`.
    fn py_eq_impl(&self, other: &Value, vm: &mut VM<'h>) -> RunResult<Option<bool>> {
        let Value::Ref(id) = other else { return Ok(None) };
        let HeapData::Code(other) = vm.heap.get(*id) else {
            return Ok(None);
        };
        let this = self.get(vm.heap);
        Ok(Some(this.source == other.source && this.mode == other.mode))
    }

    fn py_hash(&self, vm: &mut VM<'h>) -> RunResult<Option<HashValue>> {
        let mut hasher = DefaultHasher::new();
        let code = self.get(vm.heap);
        code.source.hash(&mut hasher);
        code.mode.hash(&mut hasher);
        Ok(Some(HashValue::new(hasher.finish())))
    }

    /// CPython writes `<code object <module> at 0x.., file "f.py", line 1>`.
    /// Monty has no line for a whole snippet, so it names the file alone.
    fn py_repr_fmt(&self, f: &mut impl Write, vm: &mut VM<'h>, _heap_ids: &mut LazyHeapSet) -> RunResult<()> {
        Ok(write!(
            f,
            "<code object <module>, file \"{}\">",
            self.get(vm.heap).filename()
        )?)
    }
}

impl HeapItem for Code {
    fn py_dec_ref_ids(&mut self, _stack: &mut Vec<HeapId>) {}
}
