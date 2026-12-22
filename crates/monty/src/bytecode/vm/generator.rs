//! Generator objects and the VM operations that run them.
//!
//! A generator's frame runs on the ordinary frame stack, so host calls inside it
//! suspend and snapshot like any other call. Advancing one is a call: `py_next`
//! pushes the frame and returns `FramePushed`, `yield` returns to the caller as
//! `ReturnValue` would (honouring `should_return`), and `return` raises
//! `StopIteration(value)` in the caller. `for`, `next()` and synchronous
//! consumers therefore drive generators through their existing frame handling.

use std::{borrow::Cow, fmt::Write, mem};

use monty_macros::pyattrs;
use monty_types::ResourceTracker;
use serde::{Deserialize, Serialize};

use super::{CallFrame, FrameNamespace, FrameResult, VM, exceptions::CaughtException, namespace::function_namespace};
use crate::{
    args::ArgValues,
    bytecode::{CallResult, FrameExit, RunReentryGuard},
    defer_drop,
    exception_private::{ExcType, ExcTypeExt, ExceptionValue, RunError, RunResult, SimpleException},
    frozen::FrozenFunction,
    hash::{HashValue, identity_hash},
    heap::{
        ContainsHeap, DropGuard, DropWithContext, Heap, HeapData, HeapId, HeapItem, HeapObjectRead, HeapReadOutput,
        HeapReader,
    },
    intern::{CompileInterns, FunctionId, Interns, StaticStrings},
    py_attrs::PyAttrs,
    py_value::PyValue,
    types::{
        LazyHeapSet, List, PyTrait, Type, TypeRef, exception_slots::is_exception_object, py_trait::PyObjectIdentity,
        str::PyStr,
    },
    value::Value,
};

/// The bytes of a `Yield` instruction: the opcode and its mode operand.
const YIELD_INSTRUCTION_LEN: usize = 2;

/// The bytes `GetAwaitable` skips when it settles an `await` itself: the `LoadNone` and
/// `Yield` of the delegation the compiler puts after it.
pub(super) const AWAIT_DELEGATION_LEN: usize = 1 + YIELD_INSTRUCTION_LEN;

/// A generator object: a call to a function containing `yield`, whose frame runs
/// only while the generator is advanced.
///
/// A coroutine, the result of calling an `async def`, is one too: `await` delegates to
/// it as `yield from` does, so it suspends and resumes the same way.
#[derive(Debug, Serialize, Deserialize)]
#[serde(try_from = "DumpedGenerator")]
pub(crate) struct Generator {
    /// The generator function, for `repr` and to find the frame's code.
    #[serde(rename = "F")]
    function_id: FunctionId,
    /// Owned: the defining function's globals dict, `None` under slot globals.
    #[serde(rename = "G", default)]
    globals: Option<HeapId>,
    /// Owned: the namespace of an `eval()` / `exec()` snippet whose body awaits at its top
    /// level, which then has no `globals`.
    #[serde(rename = "N", default, skip_serializing_if = "Option::is_none")]
    snippet: Option<Box<FrameNamespace>>,
    #[serde(rename = "S")]
    state: GeneratorState,
    #[serde(rename = "K", default, skip_serializing_if = "GeneratorKind::is_generator")]
    kind: GeneratorKind,
}

/// What made a generator object: a `def` with `yield`, or an `async def`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum GeneratorKind {
    #[default]
    #[serde(rename = "G")]
    Generator,
    /// Awaited rather than iterated: it has no `__iter__` or `__next__`, and once over it is spent.
    #[serde(rename = "C")]
    Coroutine,
}

impl GeneratorKind {
    /// Whether this is the default kind, which serialization omits.
    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "serde's skip_serializing_if passes a reference"
    )]
    fn is_generator(&self) -> bool {
        *self == Self::Generator
    }

    /// The Python type name, as reprs and error messages show it.
    fn name(self) -> &'static str {
        match self {
            Self::Generator => "generator",
            Self::Coroutine => "coroutine",
        }
    }
}

/// Where a generator's frame state lives: saved in the generator, or on the VM stacks while it runs.
#[derive(Debug, Serialize, Deserialize)]
enum GeneratorState {
    /// Arguments bound; the body has not started.
    #[serde(rename = "C")]
    Created(SavedFrame),
    /// Paused after a `yield`; resuming pushes the sent value as its result.
    #[serde(rename = "S")]
    Suspended(SavedFrame),
    /// The frame is on the VM frame stack, which owns its values. Keeps the
    /// buffers emptied by resuming, so the next yield reuses their allocations.
    #[serde(rename = "R")]
    Running {
        #[serde(skip)]
        stack: Vec<Value>,
        #[serde(skip)]
        exceptions: Vec<CaughtException>,
    },
    /// Returned or raised; advancing it again reports exhaustion.
    #[serde(rename = "D")]
    Completed,
    /// Completed, still owning the bound locals an older dump's coroutine kept after it
    /// started. `release_legacy_coroutines` empties it as the dump loads.
    #[serde(skip)]
    LegacySpent(Vec<Value>),
}

/// A generator as a dump holds it: its own fields, or those of the `asyncio.Coroutine`
/// that dumps up to [`LEGACY_COROUTINE_DUMP_VERSION`] wrote for an `async def` call.
#[derive(Deserialize)]
struct DumpedGenerator {
    #[serde(rename = "F", alias = "func_id")]
    function_id: FunctionId,
    #[serde(rename = "G", alias = "globals", default)]
    globals: Option<HeapId>,
    #[serde(rename = "N", default)]
    snippet: Option<Box<FrameNamespace>>,
    #[serde(rename = "S", default)]
    state: Option<GeneratorState>,
    #[serde(rename = "K", default)]
    kind: GeneratorKind,
    /// A legacy coroutine's bound locals.
    #[serde(default)]
    namespace: Option<Vec<Value>>,
    #[serde(rename = "state", default)]
    coroutine_state: Option<LegacyCoroutineState>,
}

/// The state a legacy coroutine stored: only `New` had not started.
#[derive(Deserialize)]
enum LegacyCoroutineState {
    New,
    Running,
    Completed,
}

/// The last dump version that wrote coroutines as `asyncio.Coroutine` objects.
pub(crate) const LEGACY_COROUTINE_DUMP_VERSION: u16 = 19;

impl TryFrom<DumpedGenerator> for Generator {
    type Error = &'static str;

    fn try_from(dumped: DumpedGenerator) -> Result<Self, Self::Error> {
        let DumpedGenerator {
            function_id,
            globals,
            snippet,
            state,
            kind,
            namespace,
            coroutine_state,
        } = dumped;
        let (state, kind) = match (state, namespace, coroutine_state) {
            (Some(state), None, None) => (state, kind),
            (None, Some(locals), Some(LegacyCoroutineState::New)) => (
                GeneratorState::Created(SavedFrame::unstarted(locals)),
                GeneratorKind::Coroutine,
            ),
            (None, Some(locals), Some(LegacyCoroutineState::Running | LegacyCoroutineState::Completed)) => {
                (GeneratorState::LegacySpent(locals), GeneratorKind::Coroutine)
            }
            _ => return Err("a generator holds either its state or a legacy coroutine's"),
        };
        Ok(Self {
            function_id,
            globals,
            snippet,
            state,
            kind,
        })
    }
}

/// A paused generator frame, detached from the VM's stacks.
#[derive(Debug, Serialize, Deserialize)]
struct SavedFrame {
    #[serde(rename = "P")]
    ip: usize,
    #[serde(rename = "L")]
    locals_count: u16,
    /// Owned: the frame's locals, then its operands, from its stack base.
    #[serde(rename = "S")]
    stack: Vec<Value>,
    /// Owned: exceptions the frame is handling, so a bare `raise` after a yield re-raises them.
    #[serde(rename = "E")]
    exceptions: Vec<CaughtException>,
    /// Paused in a `yield from`: `ip` is the `Yield` instruction and the delegate tops `stack`,
    /// so `throw()` and `close()` reach the delegate first.
    #[serde(rename = "Y", default, skip_serializing_if = "is_false")]
    delegating: bool,
}

/// Whether a flag is unset, which serialization omits.
#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
fn is_false(flag: &bool) -> bool {
    !*flag
}

impl SavedFrame {
    /// The frame of a body that has not started: its bound locals and nothing else.
    fn unstarted(locals: Vec<Value>) -> Self {
        let locals_count = u16::try_from(locals.len()).expect("function namespace size exceeds u16");
        Self {
            ip: 0,
            locals_count,
            stack: locals,
            exceptions: Vec::new(),
            delegating: false,
        }
    }
}

impl Generator {
    /// Creates a generator from bound locals, taking ownership of them and of `globals`.
    pub(super) fn new(
        function_id: FunctionId,
        locals: Vec<Value>,
        globals: Option<HeapId>,
        kind: GeneratorKind,
    ) -> Self {
        Self {
            function_id,
            globals,
            snippet: None,
            state: GeneratorState::Created(SavedFrame::unstarted(locals)),
            kind,
        }
    }

    /// A coroutine over the body of a snippet that awaits at its top level, owning `namespace`.
    fn snippet(function_id: FunctionId, namespace: Box<FrameNamespace>) -> Self {
        Self {
            function_id,
            globals: None,
            snippet: Some(namespace),
            state: GeneratorState::Created(SavedFrame::unstarted(Vec::new())),
            kind: GeneratorKind::Coroutine,
        }
    }

    /// The namespace for a frame of its body, with references of its own.
    fn frame_namespace(&self, heap: &impl ContainsHeap) -> Option<Box<FrameNamespace>> {
        match &self.snippet {
            Some(namespace) => Some(Box::new(namespace.clone_owned(heap))),
            None => function_namespace(self.globals, heap),
        }
    }

    /// The generator function.
    pub(crate) fn function_id(&self) -> FunctionId {
        self.function_id
    }

    /// Whether an `async def` made it.
    pub(crate) fn is_coroutine(&self) -> bool {
        self.kind == GeneratorKind::Coroutine
    }

    /// Whether its body has not started.
    pub(crate) fn is_unstarted(&self) -> bool {
        matches!(self.state, GeneratorState::Created(_))
    }

    /// Whether its body has returned or raised, so it gives no more values.
    fn is_over(&self) -> bool {
        matches!(self.state, GeneratorState::Completed | GeneratorState::LegacySpent(_))
    }

    /// `generator` or `coroutine`.
    pub(crate) fn py_type(&self) -> Type {
        match self.kind {
            GeneratorKind::Generator => Type::WalkGenerator,
            GeneratorKind::Coroutine => Type::Coroutine,
        }
    }

    /// Takes an unstarted coroutine's bound locals for a caller that runs its body as an
    /// ordinary frame, leaving the coroutine spent: a task's root coroutine, or one awaited
    /// by the `Await` of bytecode compiled before `await` delegated.
    ///
    /// Returns the function and the bound locals.
    fn start_inline(&mut self) -> RunResult<(FunctionId, Vec<Value>)> {
        match mem::replace(&mut self.state, GeneratorState::Completed) {
            GeneratorState::Created(saved) => Ok((self.function_id, saved.stack)),
            state => {
                self.state = state;
                Err(ExcType::cannot_reuse_already_awaited_coroutine())
            }
        }
    }

    /// What the host sees when one crosses the boundary: the sandbox `repr` without its address.
    pub(crate) fn boundary_repr(&self, interns: &Interns) -> String {
        format!("<{} object {}>", self.kind.name(), self.name(interns))
    }

    /// The generator function's `__qualname__`, which both reprs show.
    fn name<'a>(&self, interns: &'a Interns) -> Cow<'a, str> {
        interns.get_function(self.function_id).qualname().render(interns)
    }

    /// Visits every owned heap reference, for cycle collection.
    pub(crate) fn for_each_child_id(&self, mut on_child: impl FnMut(HeapId)) {
        if let Some(globals) = self.globals {
            on_child(globals);
        }
        if let Some(namespace) = &self.snippet {
            namespace.for_each_child_id(&mut on_child);
        }
        match &self.state {
            GeneratorState::Created(saved) | GeneratorState::Suspended(saved) => {
                let exceptions = saved.exceptions.iter().map(CaughtException::value);
                for value in saved.stack.iter().chain(exceptions) {
                    if let Value::Ref(id) = value {
                        on_child(*id);
                    }
                }
            }
            GeneratorState::LegacySpent(locals) => locals.iter().filter_map(Value::ref_id).for_each(on_child),
            GeneratorState::Running { .. } | GeneratorState::Completed => {}
        }
    }
}

impl HeapItem for Generator {
    fn py_dec_ref_ids(&mut self, stack: &mut Vec<HeapId>) {
        if let Some(globals) = self.globals.take() {
            stack.push(globals);
        }
        if let Some(mut namespace) = self.snippet.take() {
            namespace.py_dec_ref_ids(stack);
        }
        match &mut self.state {
            GeneratorState::Created(saved) | GeneratorState::Suspended(saved) => {
                let exceptions = saved.exceptions.iter_mut().map(CaughtException::value_mut);
                for value in saved.stack.iter_mut().chain(exceptions) {
                    value.py_dec_ref_ids(stack);
                }
            }
            GeneratorState::LegacySpent(locals) => {
                for value in locals {
                    value.py_dec_ref_ids(stack);
                }
            }
            GeneratorState::Running { .. } | GeneratorState::Completed => {}
        }
    }
}

impl<'h> PyTrait<'h> for HeapObjectRead<'h, Generator> {
    fn py_type(&self, vm: &VM<'h>) -> TypeRef {
        self.get(vm.heap).py_type().into()
    }

    fn py_hash(&self, _: &mut VM<'h>) -> RunResult<Option<HashValue>> {
        Ok(Some(identity_hash(self.id())))
    }

    fn py_is_iterable(&self, vm: &VM<'h>) -> bool {
        !self.get(vm.heap).is_coroutine()
    }

    fn py_is_iterator(&self, vm: &VM<'h>) -> bool {
        !self.get(vm.heap).is_coroutine()
    }

    fn py_iter(&self, vm: &mut VM<'h>) -> RunResult<CallResult> {
        if self.get(vm.heap).is_coroutine() {
            Err(ExcType::type_error_not_iterable(GeneratorKind::Coroutine.name()))
        } else {
            Ok(CallResult::Value(self.clone_value(vm.heap)))
        }
    }

    fn py_next(&mut self, vm: &mut VM<'h>) -> RunResult<Option<CallResult>> {
        if self.get(vm.heap).is_coroutine() {
            Err(ExcType::type_error_not_iterator(GeneratorKind::Coroutine.name()))
        } else {
            vm.resume_generator(self.id(), Value::None)
        }
    }

    fn py_repr_fmt(&self, f: &mut impl Write, vm: &mut VM<'h>, _: &mut LazyHeapSet) -> RunResult<()> {
        let generator = self.get(vm.heap);
        let (kind, name) = (generator.kind.name(), generator.name(vm.interns));
        let at = vm.heap.at(self.py_identity().encoded());
        Ok(write!(f, "<{kind} object {name}{at}>")?)
    }
}

/// The `generator` type's methods.
pub(crate) struct PyGeneratorImpl;

#[pyattrs(pytrait_adapters(__iter__, __next__))]
impl<'heap> PyAttrs<'heap> for PyGeneratorImpl {
    type Receiver = HeapObjectRead<'heap, Generator>;

    #[pymethod(Send)]
    fn send<'h>(this: &HeapObjectRead<'h, Generator>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<CallResult> {
        let value = args.get_one_arg("generator.send", vm.heap)?;
        vm.resume_generator(this.id(), value)?
            .ok_or_else(ExcType::stop_iteration)
    }

    #[pymethod(Throw)]
    fn throw<'h>(this: &HeapObjectRead<'h, Generator>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<CallResult> {
        let value = args.get_one_arg("generator.throw", vm.heap)?;
        vm.throw_generator(this.id(), value)
    }

    #[pymethod(Close)]
    fn close<'h>(this: &HeapObjectRead<'h, Generator>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<CallResult> {
        args.check_zero_args("generator.close", vm.heap)?;
        vm.close_generator(this.id())?;
        Ok(CallResult::Value(Value::None))
    }
}

/// The `coroutine` type's methods: those of a generator, without iteration.
pub(crate) struct PyCoroutineImpl;

#[pyattrs]
impl<'heap> PyAttrs<'heap> for PyCoroutineImpl {
    type Receiver = HeapObjectRead<'heap, Generator>;

    #[pymethod(Send)]
    fn send<'h>(this: &HeapObjectRead<'h, Generator>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<CallResult> {
        PyGeneratorImpl::send(this, args, vm)
    }

    #[pymethod(Throw)]
    fn throw<'h>(this: &HeapObjectRead<'h, Generator>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<CallResult> {
        PyGeneratorImpl::throw(this, args, vm)
    }

    #[pymethod(Close)]
    fn close<'h>(this: &HeapObjectRead<'h, Generator>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<CallResult> {
        PyGeneratorImpl::close(this, args, vm)
    }
}

/// A frame's part in running generators; `Plain` for ordinary frames.
///
/// An enum rather than an `Option` and a flag, which would pad every `CallFrame` by 8 bytes.
/// A delegate frame advances its caller's `yield from`: the caller yields what the
/// frame produces, and resumes when it is exhausted.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) enum GeneratorRole {
    #[default]
    #[serde(rename = "P")]
    Plain,
    /// A generator's own body; see [`RunningGenerator`].
    #[serde(rename = "G")]
    Generator(RunningGenerator),
    /// A `__next__` method or frozen helper advancing a delegate.
    #[serde(rename = "D")]
    Delegate,
    /// A generator's body that is also its caller's delegate.
    #[serde(rename = "B")]
    DelegateGenerator(RunningGenerator),
}

impl GeneratorRole {
    /// Whether this is an ordinary frame, which serialization can omit.
    pub(super) fn is_plain(&self) -> bool {
        matches!(self, Self::Plain)
    }

    /// Whether this frame is a generator's own body.
    pub(super) fn is_generator(&self) -> bool {
        matches!(self, Self::Generator(_) | Self::DelegateGenerator(_))
    }

    /// Whether this frame advances its caller's `yield from` delegate.
    fn is_delegate(&self) -> bool {
        matches!(self, Self::Delegate | Self::DelegateGenerator(_))
    }

    /// Marks a frame just pushed by `yield from` as advancing its delegate.
    fn mark_delegate(&mut self) {
        *self = match mem::take(self) {
            Self::Generator(running) => Self::DelegateGenerator(running),
            _ => Self::Delegate,
        };
    }

    /// Takes the running generator's reference, keeping whether the frame is a delegate.
    fn take_running(&mut self) -> Option<RunningGenerator> {
        match mem::take(self) {
            Self::Generator(running) => Some(running),
            Self::DelegateGenerator(running) => {
                *self = Self::Delegate;
                Some(running)
            }
            other => {
                *self = other;
                None
            }
        }
    }
}

impl<C: ContainsHeap> DropWithContext<C> for GeneratorRole {
    fn drop_with(self, ctx: &mut C) {
        if let Self::Generator(running) | Self::DelegateGenerator(running) = self {
            running.drop_with(ctx);
        }
    }
}

/// Owned reference from a running generator's frame to its [`Generator`], which
/// stays `Running` until the frame yields or returns. Dropping it means the frame
/// was abandoned (an exception unwound it, or its task or snapshot was discarded),
/// so the generator completes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct RunningGenerator(HeapId);

impl RunningGenerator {
    /// Marks the generator exhausted and releases its saved buffers.
    fn complete(&self, heap: &mut HeapReader<'_>) {
        let HeapReadOutput::Generator(generator) = heap.read(self.0) else {
            unreachable!("a running generator frame owns its generator");
        };
        let state @ GeneratorState::Running { .. } = &mut generator.get_mut(heap).state else {
            unreachable!("a generator frame's generator is running");
        };
        let previous = mem::replace(state, GeneratorState::Completed);
        let GeneratorState::Running { stack, exceptions } = previous else {
            unreachable!("just took a running generator's buffers");
        };
        drop(generator);
        (stack, exceptions).drop_with(heap);
    }

    /// Releases the frame's reference after its caller has set the generator state.
    fn release(self, heap: &mut impl ContainsHeap) {
        heap.dec_ref(self.0);
    }
}

impl<C: ContainsHeap> DropWithContext<C> for RunningGenerator {
    fn drop_with(self, ctx: &mut C) {
        ctx.with_reader(|heap| self.complete(heap));
        self.release(ctx);
    }
}

impl VM<'_> {
    /// Whether `value` is a generator, not a coroutine, with values left to give.
    pub(crate) fn is_unfinished_generator(&self, value: &Value) -> bool {
        let Value::Ref(id) = *value else { return false };
        matches!(self.heap.get(id), HeapData::Generator(generator) if !generator.is_coroutine() && !generator.is_over())
    }

    /// Whether reading `value` may run Python that calls the host: an unfinished generator, or a
    /// `map` or `filter` object, whose callback or source runs on each step.
    pub(crate) fn reads_in_frame(&self, value: &Value) -> bool {
        let Value::Ref(id) = *value else { return false };
        matches!(self.heap.get(id), HeapData::MapFilter(_)) || self.is_unfinished_generator(value)
    }

    /// Reads the iterator at `slot` of the stack whole before the instruction about to run reads it.
    ///
    /// A new list takes the iterator's place, a frozen frame fills it on the VM's own loop, so a
    /// call to the host in a generator's body or in a callback of `map` or `filter` suspends the run,
    /// and the instruction runs again, on the list. Returns `false`, and changes nothing, when no
    /// such iterator stands at the slot; see [`Self::reads_in_frame`].
    pub(super) fn fill_generator(&mut self, slot: usize) -> RunResult<bool> {
        if !self.reads_in_frame(&self.stack[slot]) {
            return Ok(false);
        }
        let list = List::empty(self.heap);
        let out = list.clone_with_heap(self.heap);
        let generator = mem::replace(&mut self.stack[slot], list);
        self.current_frame.ip = self.instruction_ip;
        let CallResult::FramePushed = self.call_frozen_exact(FrozenFunction::Fill, [generator, out])? else {
            unreachable!("a frozen call pushes its frame")
        };
        self.current_frame_mut().result = FrameResult::Discard;
        Ok(true)
    }

    /// Creates the generator or coroutine a call returns, owning `locals`.
    pub(super) fn create_generator(
        &mut self,
        function_id: FunctionId,
        locals: Vec<Value>,
        globals: Option<HeapId>,
        kind: GeneratorKind,
    ) -> Value {
        if let Some(globals) = globals {
            self.heap.inc_ref(globals);
        }
        let generator = Generator::new(function_id, locals, globals, kind);
        Value::allocate(generator, self.heap)
    }

    /// Makes the coroutine of a snippet whose body awaits at its top level, publishing its code.
    ///
    /// Nothing runs until the coroutine is resumed, which reserves the recursion level of
    /// its frame, so admission here has nothing that can fail.
    pub(crate) fn snippet_coroutine(
        &mut self,
        function_id: FunctionId,
        overlay: CompileInterns<'_>,
        namespace: Box<FrameNamespace>,
    ) -> Value {
        overlay.commit();
        Value::allocate(Generator::snippet(function_id, namespace), self.heap)
    }

    /// Resumes a generator with `sent` (`None` for `next()`), pushing its frame.
    ///
    /// Returns `None` when it is already exhausted. The frame's yield becomes the
    /// call's result and its return raises `StopIteration` in the caller.
    pub(crate) fn resume_generator(&mut self, id: HeapId, sent: Value) -> RunResult<Option<CallResult>> {
        let mut sent = DropGuard::new(sent, self);
        let (value, this) = sent.as_parts();
        let HeapReadOutput::Generator(generator) = this.heap.read(id) else {
            unreachable!("resume_generator requires a generator")
        };
        let generator = generator.get(this.heap);
        let kind = generator.kind;
        match &generator.state {
            GeneratorState::Running { .. } => return Err(already_executing(kind)),
            // An exhausted generator stops again; a coroutine that is over is spent.
            GeneratorState::Completed | GeneratorState::LegacySpent(_) => {
                return match kind {
                    GeneratorKind::Generator => Ok(None),
                    GeneratorKind::Coroutine => Err(ExcType::cannot_reuse_already_awaited_coroutine()),
                };
            }
            GeneratorState::Created(_) if !matches!(value, Value::None) => {
                return Err(ExcType::type_error(format!(
                    "can't send non-None value to a just-started {}",
                    kind.name()
                )));
            }
            GeneratorState::Created(_) | GeneratorState::Suspended(_) => {}
        }
        // Reserve the frame's recursion level before taking any state, so a
        // `RecursionError` leaves the generator resumable.
        if !this.current_frame.is_parked {
            this.incr_recursion()?;
        }
        let (sent, this) = sent.into_parts();
        this.install_generator_frame(id, Some(sent));
        Ok(Some(CallResult::FramePushed))
    }

    /// Moves a created or suspended generator's frame onto the VM's stacks as the current
    /// frame, its recursion level already reserved. `sent` becomes the result of the `yield`
    /// it is paused at; `None` pushes nothing, for a frame about to raise instead.
    fn install_generator_frame(&mut self, id: HeapId, sent: Option<Value>) {
        let this = self;
        let HeapData::Generator(generator) = this.heap.get(id) else {
            unreachable!("install_generator_frame requires a generator")
        };
        let namespace = generator.frame_namespace(&*this.heap);
        let HeapReadOutput::Generator(generator) = this.heap.read(id) else {
            unreachable!("install_generator_frame requires a generator")
        };
        let running = GeneratorState::Running {
            stack: Vec::new(),
            exceptions: Vec::new(),
        };
        let generator = generator.get_mut(this.heap);
        let (started, mut saved) = match mem::replace(&mut generator.state, running) {
            GeneratorState::Created(saved) => (false, saved),
            GeneratorState::Suspended(saved) => (true, saved),
            _ => unreachable!("checked above"),
        };
        let function_id = generator.function_id;

        let stack_base = this.stack.len();
        let exception_stack_base = this.exception_stack.len();
        this.stack.append(&mut saved.stack);
        this.exception_stack.append(&mut saved.exceptions);
        match sent {
            Some(sent) if started => this.push(sent),
            sent => sent.drop_with(this),
        }
        // Keep the emptied buffers for the next yield.
        if let HeapReadOutput::Generator(generator) = this.heap.read(id)
            && let GeneratorState::Running { stack, exceptions } = &mut generator.get_mut(this.heap).state
        {
            // drop-lint: ignore drop std::vec::Vec<value::Value> — TODO: triage refcount finding.
            *stack = saved.stack;
            // drop-lint: ignore drop std::vec::Vec<bytecode::vm::exceptions::CaughtException> — TODO: triage refcount finding.
            *exceptions = saved.exceptions;
        }

        this.heap.inc_ref(id);
        let mut frame = CallFrame::new_function(
            &this.interns.get_function(function_id).code,
            stack_base,
            saved.locals_count,
            exception_stack_base,
            function_id,
            this.current_offset(),
            namespace,
        );
        frame.ip = saved.ip;
        frame.generator = GeneratorRole::Generator(RunningGenerator(id));
        this.push_admitted_frame(frame);
    }

    /// `generator.throw(exc)`: raises `exc` at the `yield` the generator is paused at, or,
    /// through `yield from`, in the generator it delegates to. A generator that is not
    /// paused raises `exc` at the caller and is exhausted.
    ///
    /// The raise is the loop's to make, from the generator's own frame: its handlers get
    /// their turn and the object thrown is the one they bind.
    pub(crate) fn throw_generator(&mut self, id: HeapId, exc: Value) -> RunResult<CallResult> {
        if let HeapData::Generator(generator) = self.heap.get(id)
            && generator.is_coroutine()
            && matches!(
                generator.state,
                GeneratorState::Completed | GeneratorState::LegacySpent(_)
            )
        {
            exc.drop_with(self);
            return Err(ExcType::cannot_reuse_already_awaited_coroutine());
        }
        let exc = self.instantiate_raised(exc)?;
        if !is_exception_object(&exc, self.heap) {
            let message = format!(
                "exceptions must be classes or instances deriving from BaseException, not {}",
                exc.py_type_name(self)
            );
            exc.drop_with(self);
            return Err(ExcType::type_error(message));
        }
        if let Err(error) = self.install_thrown_frames(id, false) {
            exc.drop_with(self);
            return Err(error);
        }
        let error = self.make_exception(&exc, true);
        Ok(CallResult::Raised {
            error: Box::new(error),
            value: exc,
        })
    }

    /// `generator.close()`: raises `GeneratorExit` at the `yield` the generator is paused at
    /// and runs it to its end, so its `finally` blocks run where they stand.
    ///
    /// The body runs to completion here, as a nested run: it cannot suspend to the host.
    /// A body that yields again is refused, as CPython refuses it.
    pub(crate) fn close_generator(&mut self, id: HeapId) -> RunResult<()> {
        let HeapData::Generator(generator) = self.heap.get(id) else {
            unreachable!("close_generator requires a generator")
        };
        if !matches!(generator.state, GeneratorState::Suspended(_)) {
            // Nothing is paused, so there is no `finally` to run.
            return self.install_thrown_frames(id, true);
        }
        self.enter_run_reentry()?;
        let mut guard = RunReentryGuard::new(self);
        match guard.drive_close(id) {
            Err(RunError::Exc(raise))
                if matches!(raise.exc.exc_type(), ExcType::GeneratorExit | ExcType::StopIteration) =>
            {
                Ok(())
            }
            outcome => outcome,
        }
    }

    /// Raises `GeneratorExit` in the suspended generator `id` and runs it until it leaves.
    fn drive_close(&mut self, id: HeapId) -> RunResult<()> {
        self.install_thrown_frames(id, true)?;
        let exit = ExceptionValue::allocate(SimpleException::new_none(ExcType::GeneratorExit), self.heap);
        let error = self.make_exception(&exit, true);
        if let Some(error) = self.handle_exception_with_value(error, Some(exit)) {
            return Err(error);
        }
        loop {
            match self.run()? {
                FrameExit::Return(value) => {
                    value.drop_with(self);
                    return Err(
                        SimpleException::new_msg(ExcType::RuntimeError, "generator ignored GeneratorExit").into(),
                    );
                }
                FrameExit::AttrLookup {
                    effect: Some(effect), ..
                } => {
                    let value = effect.apply(None, self);
                    self.push(value);
                }
                exit => {
                    let error = self.unsupported_frame_exit(exit);
                    if let Some(error) = self.handle_exception_with_value(error, None) {
                        return Err(error);
                    }
                }
            }
        }
    }

    /// Puts the suspended generator `id` back on the frame stack to raise in, with every
    /// generator it delegates to through `yield from`, innermost current. `should_return`
    /// marks the outermost frame, for a nested run that stops there.
    ///
    /// A generator that is not suspended is completed instead, leaving the raise at the
    /// caller; one already running is refused.
    fn install_thrown_frames(&mut self, id: HeapId, should_return: bool) -> RunResult<()> {
        let chain = self.delegation_chain(id)?;
        // Reserve every level first, so the chain goes on whole or not at all.
        self.heap
            .tracker()
            .check_recursion_depth(self.recursion_depth + chain.len())?;
        for (index, (generator, delegating)) in chain.into_iter().enumerate() {
            if !self.current_frame.is_parked {
                self.incr_recursion()?;
            }
            self.install_generator_frame(generator, None);
            if index == 0 {
                self.current_frame.should_return = should_return;
            } else {
                self.current_frame.generator.mark_delegate();
            }
            // Handlers are found at the `Yield` the frame is paused at; a delegating
            // frame was rewound to it, and is where its delegate's frame returns to.
            let ip = self.current_frame.ip;
            self.instruction_ip = if delegating { ip } else { ip - YIELD_INSTRUCTION_LEN };
        }
        Ok(())
    }

    /// The suspended generators a throw into `id` travels through, outermost first, each
    /// with whether it delegates to the next. Empty when `id` is not suspended, after
    /// completing it.
    fn delegation_chain(&mut self, id: HeapId) -> RunResult<Vec<(HeapId, bool)>> {
        let mut chain = Vec::new();
        let mut current = id;
        loop {
            let HeapData::Generator(generator) = self.heap.get(current) else {
                unreachable!("a delegation chain holds generators")
            };
            match &generator.state {
                GeneratorState::Running { .. } if chain.is_empty() => {
                    return Err(already_executing(generator.kind));
                }
                GeneratorState::Suspended(saved) => {
                    // A delegate that is no suspended generator has no frame to raise in:
                    // the raise lands in the generator delegating to it.
                    let delegate = saved
                        .delegating
                        .then(|| saved.stack.last().and_then(Value::ref_id))
                        .flatten()
                        .filter(|&delegate| {
                            matches!(self.heap.get(delegate), HeapData::Generator(inner)
                                if matches!(inner.state, GeneratorState::Suspended(_)))
                        });
                    chain.push((current, delegate.is_some()));
                    match delegate {
                        Some(delegate) => current = delegate,
                        None => return Ok(chain),
                    }
                }
                _ if chain.is_empty() => {
                    self.complete_generator(current);
                    return Ok(chain);
                }
                _ => unreachable!("only suspended generators are delegated to"),
            }
        }
    }

    /// Exhausts a generator that is not running, releasing its saved frame.
    fn complete_generator(&mut self, id: HeapId) {
        let HeapReadOutput::Generator(generator) = self.heap.read(id) else {
            unreachable!("complete_generator requires a generator")
        };
        let state = mem::replace(&mut generator.get_mut(self.heap).state, GeneratorState::Completed);
        match state {
            GeneratorState::Created(saved) | GeneratorState::Suspended(saved) => {
                saved.stack.drop_with(self);
                saved.exceptions.drop_with(self);
            }
            GeneratorState::LegacySpent(locals) => locals.drop_with(self),
            GeneratorState::Running { .. } | GeneratorState::Completed => {}
        }
    }

    /// `generator` or `coroutine` when the current frame runs one's body.
    pub(super) fn current_generator_name(&self) -> Option<&'static str> {
        let (GeneratorRole::Generator(running) | GeneratorRole::DelegateGenerator(running)) =
            &self.current_frame.generator
        else {
            return None;
        };
        match self.heap.get(running.0) {
            HeapData::Generator(generator) => Some(generator.kind.name()),
            _ => None,
        }
    }

    /// Takes an unstarted coroutine's frame state to run its body as an ordinary frame;
    /// see [`Generator::start_inline`].
    /// Gives the namespace for its frame too, with references of its own.
    pub(super) fn start_coroutine_inline(
        &mut self,
        id: HeapId,
    ) -> RunResult<(FunctionId, Vec<Value>, Option<Box<FrameNamespace>>)> {
        let HeapReadOutput::Generator(coroutine) = self.heap.read(id) else {
            unreachable!("start_coroutine_inline requires a coroutine")
        };
        let (function_id, locals) = coroutine.get_mut(self.heap).start_inline()?;
        let HeapData::Generator(coroutine) = self.heap.get(id) else {
            unreachable!("start_coroutine_inline requires a coroutine")
        };
        Ok((function_id, locals, coroutine.frame_namespace(&*self.heap)))
    }

    /// Executes `Yield` in `YIELD_VALUE` mode: pops the value and suspends.
    ///
    /// Returns the value when the generator's frame was run by a synchronous
    /// consumer, which must leave the run loop with it.
    pub(super) fn yield_value(&mut self) -> RunResult<Option<FrameExit>> {
        let value = self.pop();
        self.yield_to_caller(value)
    }

    /// Suspends the current generator frame and gives `value` to its caller.
    ///
    /// A delegate's caller is an outer generator paused at its `yield from`,
    /// which yields the same value in turn, so this repeats up the chain.
    /// A task's root coroutine runs as an ordinary frame, which nothing drives to take
    /// the value: the yield fails there, as CPython's task step refuses it.
    fn yield_to_caller(&mut self, value: Value) -> RunResult<Option<FrameExit>> {
        let mut delegating = false;
        loop {
            if delegating && !self.current_frame.generator.is_generator() {
                return Err(self.bad_yield(value));
            }
            let (should_return, delegate) = self.suspend_generator_frame(delegating);
            delegating = delegate;
            if should_return {
                return Ok(Some(FrameExit::Return(value)));
            }
            if !delegate {
                self.push(value);
                return Ok(None);
            }
        }
    }

    /// Moves the current generator frame's state into its generator and
    /// restores the caller, returning the frame's `should_return` and delegate flags.
    fn suspend_generator_frame(&mut self, delegating: bool) -> (bool, bool) {
        let caller = self.suspended_frames.pop().expect("a generator frame has a caller");
        let mut frame = mem::replace(&mut self.current_frame, caller);
        let running = frame.generator.take_running().expect("yield outside a generator frame");
        // Generator frames only ever carry their function's globals, which the generator owns.
        frame.namespace.take().drop_with(self.heap);

        // Scoped so the reader is released before the `dec_ref` below can free the generator.
        {
            let HeapReadOutput::Generator(generator) = self.heap.read(running.0) else {
                unreachable!("a running generator frame owns its generator")
            };
            let generator = generator.get_mut(self.heap);
            let GeneratorState::Running {
                mut stack,
                mut exceptions,
            } = mem::replace(&mut generator.state, GeneratorState::Completed)
            else {
                unreachable!("a generator frame's generator is running")
                // drop-lint: ignore drop bytecode::vm::generator::GeneratorState — TODO: triage refcount finding.
            };
            stack.extend(self.stack.drain(frame.stack_base()..));
            exceptions.extend(self.exception_stack.drain(frame.exception_stack_base()..));
            generator.state = GeneratorState::Suspended(SavedFrame {
                ip: frame.ip,
                locals_count: frame.locals_count,
                stack,
                exceptions,
                delegating,
            });
        }

        self.instruction_ip = self.current_frame.ip;
        if !self.current_frame.is_parked {
            self.decr_recursion();
        }
        // Possibly the last reference: `next(make_generator())`.
        running.release(self.heap);
        (frame.should_return, frame.generator.is_delegate())
    }

    /// Executes `ReturnValue` in a generator frame: completes the generator and
    /// raises `StopIteration(value)` in the caller, or resumes a delegating caller.
    ///
    /// Returns an exception the caller's frames did not handle.
    pub(super) fn return_from_generator(&mut self, value: Value) -> Option<RunError> {
        let running = self
            .current_frame
            .generator
            .take_running()
            .expect("generator return outside a generator frame");
        let delegate = self.current_frame.generator.is_delegate();
        let call_offset = self.current_frame.call_offset;
        running.complete(self.heap);
        let should_return = self.pop_frame();
        running.release(self.heap);

        if delegate {
            self.finish_yield_from(value);
            return None;
        }
        // Raise at the call that advanced the generator, as for any failing callee.
        if let Some(offset) = call_offset {
            self.instruction_ip = offset as usize;
        }
        let exception = ExceptionValue::stop_iteration(value, self);
        let exception = Value::allocate(exception, self.heap);
        let error = self.make_exception(&exception, false);
        if should_return {
            exception.drop_with(self);
            return Some(error);
        }
        self.handle_exception_with_value(error, Some(exception))
    }

    /// The error for a value yielded through a coroutine that no generator frame drives.
    #[cold]
    #[inline(never)]
    fn bad_yield(&mut self, value: Value) -> RunError {
        let this = self;
        defer_drop!(value, this);
        match value.py_repr_string(this) {
            Ok(repr) => SimpleException::new_msg(ExcType::RuntimeError, format!("Task got bad yield: {repr}")).into(),
            Err(error) => error,
        }
    }

    /// Executes `Yield` in `YIELD_FROM` mode on `[iterator, sent]`.
    ///
    /// Each execution advances the delegate once. Rewinding to this instruction
    /// before yielding makes the next resume advance it again; exhaustion
    /// replaces the iterator with its `StopIteration` value and moves on.
    pub(super) fn yield_from(&mut self) -> RunResult<Option<FrameExit>> {
        let sent = self.pop();
        let Value::Ref(id) = *self.peek() else {
            sent.drop_with(self);
            return Err(RunError::internal("yield from: expected iterator ref on stack"));
        };
        self.current_frame.ip = self.instruction_ip;
        // A coroutine, which `await` delegates to, is no iterator: resume it directly.
        let advanced = if matches!(self.heap.read(id), HeapReadOutput::Generator(_)) {
            self.resume_generator(id, sent)
        } else if matches!(sent, Value::None) {
            PyValue::from_heap(id, self.heap).py_next(self)
        } else {
            // As in CPython, other delegates receive a sent value through their own `send`.
            let send = PyStr::Interned(self.interns.intern_static(StaticStrings::Send));
            PyValue::from_heap(id, self.heap)
                .py_call_attr(self, &send, ArgValues::One(sent))
                .map(Some)
        };
        match advanced {
            Ok(Some(CallResult::Value(value))) => self.yield_to_caller(value),
            Ok(Some(CallResult::FramePushed)) => {
                self.current_frame.generator.mark_delegate();
                Ok(None)
            }
            Ok(None) => {
                self.finish_yield_from(Value::None);
                Ok(None)
            }
            Err(error) if error.is_stop_iteration() => {
                self.finish_yield_from(Value::None);
                Ok(None)
                // drop-lint: ignore drop exception_private::RunError -- TODO: triage
            }
            Err(error) => Err(error),
            Ok(Some(other)) => {
                other.drop_with(self);
                Err(ExcType::not_implemented("yield from: this iterator cannot suspend to the host").into())
            }
        }
    }

    /// Ends a `yield from`: replaces the delegate with its result and steps past the
    /// `Yield` instruction, to which the delegating frame's `ip` was rewound.
    fn finish_yield_from(&mut self, result: Value) {
        self.pop().drop_with(self);
        self.push(result);
        self.current_frame.ip += YIELD_INSTRUCTION_LEN;
    }

    /// `ReturnValue` in a frame advancing a `yield from` delegate (a `__next__`
    /// method or a frozen helper): the caller yields the returned item.
    ///
    /// When `__next__` or `send` is a class, the frame is its `__init__`, and the
    /// instance `instantiate_class` left on the generator's stack is the item.
    pub(super) fn return_to_delegating_generator(&mut self, value: Value) -> RunResult<Option<FrameExit>> {
        let is_initializer = self.current_frame.is_initializer;
        let should_return = self.pop_frame();
        debug_assert!(!should_return, "a delegate frame is pushed by its generator's dispatch");
        if is_initializer && !matches!(value, Value::None) {
            let type_name = value.py_type_name(self);
            value.drop_with(self);
            self.pop().drop_with(self);
            Err(ExcType::type_error_init_return(type_name))
        } else {
            let item = if is_initializer { self.pop() } else { value };
            self.yield_to_caller(item)
        }
    }

    /// A `StopIteration` escaping a `yield from` delegate's frame ends the
    /// delegation: the delegating generator resumes with the exception's `value`.
    pub(super) fn end_yield_from_with(&mut self, stop: Value) {
        let result = match &stop {
            Value::Ref(id) => match self.heap.get(*id) {
                HeapData::Exception(exception) => exception.stop_iteration_value(self),
                _ => Value::None,
            },
            _ => Value::None,
        };
        stop.drop_with(self);
        let is_initializer = self.current_frame.is_initializer;
        self.pop_frame();
        if is_initializer {
            // The pending instance of a class-valued `__next__` sits above the delegate.
            self.pop().drop_with(self);
        }
        self.finish_yield_from(result);
    }
}

/// The error for advancing a generator whose frame is already running.
fn already_executing(kind: GeneratorKind) -> RunError {
    ExcType::value_error(format!("{} already executing", kind.name()))
}

/// Releases what older dumps' started coroutines still owned, leaving them plainly completed.
pub(crate) fn release_legacy_coroutines(heap: &mut Heap) {
    let ids = heap.ids_where(
        |data| matches!(data, HeapData::Generator(generator) if matches!(generator.state, GeneratorState::LegacySpent(_))),
    );
    HeapReader::with(heap, &ResourceTracker::default(), &mut (), |heap, ()| {
        for id in ids {
            let HeapReadOutput::Generator(generator) = heap.read(id) else {
                unreachable!("filtered to generators")
            };
            let state = mem::replace(&mut generator.get_mut(heap).state, GeneratorState::Completed);
            drop(generator);
            if let GeneratorState::LegacySpent(locals) = state {
                locals.drop_with(heap);
            }
        }
    });
}

impl ExceptionValue {
    /// The `StopIteration` a generator's `return value` raises: no arguments for
    /// `None`, else the value itself, also as the message when it is a string.
    pub(crate) fn stop_iteration(value: Value, vm: &mut VM<'_>) -> Self {
        let message = match value.py_value(vm) {
            PyValue::Str(string) => Some(string.as_str(vm).to_owned()),
            _ => None,
        };
        let value = if matches!(value, Value::None) {
            None
        } else {
            Some(Box::new(value))
        };
        Self {
            exception: SimpleException::new(ExcType::StopIteration, message),
            value,
        }
    }
}
