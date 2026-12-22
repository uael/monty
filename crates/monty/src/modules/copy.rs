//! Implementation of Python's `copy` module.
//!
//! CPython reaches most types through the pickle protocol (`__reduce_ex__`).
//! Monty has no pickle, so both functions dispatch on the heap type directly:
//! immutable values are shared, containers are rebuilt, and anything else
//! raises the `TypeError` CPython's pickler would. `__copy__`/`__deepcopy__`
//! are still honoured. Divergences are listed in `limitations/copy.md`.

use std::iter::once;

use crate::{
    args::{ArgValues, FromArgs},
    builtins::{Builtins, object::Object, type_::linearize},
    bytecode::VM,
    defer_drop, defer_drop_mut,
    exception_private::{ExcType, ExcTypeExt, RunError, RunResult},
    heap::{ContainsHeap, DropGuard, DropWithContext, HeapData, HeapId, HeapReadOutput},
    heap_data::{CellValue, Closure, FunctionDefaults},
    intern::StaticStrings,
    modules::ModuleFunctions,
    types::{
        Class, Dict, List, Module, OwnedTypeRef, Type, TypeRef, builtin_descriptor::BuiltinDescriptor,
        hash_table::TableCursor, instance_call_copy_hook,
    },
    value::{VALUE_SIZE, Value},
};

/// `copy` module functions, one variant per Python-visible function.
#[monty_macros::explicit_discriminants(checksum = 0x17db_11bd_e96f_cd0c)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, strum::Display, serde::Serialize, serde::Deserialize)]
pub(crate) enum CopyFunctions {
    #[strum(serialize = "copy")]
    Copy = 0,
    #[strum(serialize = "deepcopy")]
    Deepcopy = 1,
}

/// Static mapping of attribute names to functions for module creation.
const COPY_FUNCTIONS: &[(StaticStrings, CopyFunctions)] = &[
    (StaticStrings::Copy, CopyFunctions::Copy),
    (StaticStrings::Deepcopy, CopyFunctions::Deepcopy),
];

/// Creates the `copy` module.
pub fn create_module(vm: &mut VM<'_>) -> Module {
    let mut module = Module::new(StaticStrings::Copy, vm.interns);

    for (name, func) in COPY_FUNCTIONS {
        module.set_attr(*name, Value::ModuleFunction(ModuleFunctions::Copy(*func)), vm);
    }

    module
}

/// Dispatches a call to a `copy` module function.
pub(super) fn call(vm: &mut VM<'_>, function: CopyFunctions, args: ArgValues) -> RunResult<Value> {
    match function {
        CopyFunctions::Copy => call_copy(vm, args),
        CopyFunctions::Deepcopy => call_deepcopy(vm, args),
    }
}

/// A pure-Python `def` in CPython, so the parameter binds without a type check.
#[derive(FromArgs)]
#[from_args(name = "copy", style = def)]
struct CopyArgs {
    x: Value,
}

/// `copy.copy(x)`: a new object holding the *same* items as `x`.
fn call_copy(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    let CopyArgs { x } = CopyArgs::from_args(args, vm)?;
    defer_drop!(x, vm);
    shallow_copy(x, vm)
}

/// Arguments to `copy.deepcopy(x, memo=None)`.
#[derive(FromArgs)]
#[from_args(name = "deepcopy", style = def)]
struct DeepcopyArgs {
    x: Value,
    #[from_args(default = Value::None, static_string = "Memo")]
    memo: Value,
}

/// `copy.deepcopy(x, memo=None)`: rebuilds `x` and everything it holds.
fn call_deepcopy(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    let DeepcopyArgs { x, memo } = DeepcopyArgs::from_args(args, vm)?;
    defer_drop!(x, vm);
    let memo = Memo::new(memo, vm)?;
    let mut guard = DropGuard::new(memo, vm);
    let (memo, vm) = guard.as_parts_mut();
    deep_copy(x, memo, vm)
}

// ===========================================================================
// Shallow copy
// ===========================================================================

/// Returns a new container holding the very objects the original holds.
///
/// [`classify`] settles what happens to each heap type; this only spells out
/// the rebuilds, which need the typed handle its arm binds.
fn shallow_copy(value: &Value, vm: &mut VM<'_>) -> RunResult<Value> {
    let Value::Ref(id) = value else {
        return Ok(value.clone_with_heap(vm.heap));
    };
    let id = *id;
    match classify(&vm.heap.read(id), vm) {
        Copyability::Shared | Copyability::ShallowShared => Ok(value.clone_with_heap(vm.heap)),
        Copyability::Refused => Err(cannot_copy(value, vm)),
        Copyability::Rebuilt => match vm.heap.read(id) {
            HeapReadOutput::Object(_) => Ok(Value::allocate(Object, vm.heap)),
            HeapReadOutput::List(list) => {
                let items = clone_items(list.get(vm.heap).len(), vm, |index, vm| list.clone_item(index, vm))?;
                Ok(List::allocate(items, vm.heap))
            }
            HeapReadOutput::Dict(dict) => {
                let pairs = dict.clone_all_pairs(vm)?;
                let copy_id = dict.allocate_empty_like(vm);
                let filled = insert_pairs(copy_id, pairs, vm);
                release_on_error(Value::Ref(copy_id), filled, vm)
            }
            HeapReadOutput::Set(set) => {
                let copy = set.copy(vm)?;
                Ok(Value::allocate(copy, vm.heap))
            }
            HeapReadOutput::Deque(deque) => {
                let items = clone_items(deque.get(vm.heap).len(), vm, |index, vm| {
                    deque
                        .get(vm.heap)
                        .get(index)
                        .expect("index is in bounds")
                        .clone_with_heap(vm.heap)
                })?;
                Ok(deque.allocate_like(items, vm))
            }
            HeapReadOutput::NamedTuple(named) => {
                let items = clone_items(named.get(vm.heap).field_names().len(), vm, |index, vm| {
                    named.clone_item(index, vm)
                })?;
                Ok(named.allocate_like(items, vm))
            }
            HeapReadOutput::Instance(instance) => {
                if let Some(copy) = instance_call_copy_hook(id, "__copy__", None, vm)? {
                    Ok(copy)
                } else {
                    let pairs = clone_attrs(id, vm)?;
                    let copy_id = instance.allocate_empty_like(vm);
                    let filled = insert_attrs(copy_id, pairs, vm);
                    release_on_error(Value::Ref(copy_id), filled, vm)
                }
            }
            // A new binding over the same receiver and function, as CPython's
            // `getattr(obj, name)` reducer produces.
            HeapReadOutput::BoundMethod(bound) => {
                let instance = bound.get(vm.heap).instance.clone_with_heap(vm.heap);
                Ok(bound.allocate_like(instance, vm))
            }
            // A new partial over the same callable and bound values, as CPython's
            // reducer produces. Unlike the immutable containers `classify` shares,
            // this is a distinct object in CPython too, so sharing it would be visible.
            HeapReadOutput::Partial(partial) => partial.allocate_like(vm),
            // A second generator at the same point in the same sequence, which is
            // what CPython's `__getstate__`/`__setstate__` pair produces.
            HeapReadOutput::Random(random) => Ok(random.allocate_like(vm)),
            // CPython copies a stream through `__getstate__`, so its text and
            // position but not its line-ending history; a closed one refuses.
            HeapReadOutput::StringIo(stream) => {
                let copy = stream.get(vm.heap).copy(vm)?;
                Ok(Value::Ref(vm.heap.allocate(HeapData::StringIo(Box::new(copy)))))
            }
            HeapReadOutput::BytesIo(stream) => {
                let copy = stream.get(vm.heap).copy(vm)?;
                Ok(Value::Ref(vm.heap.allocate(HeapData::BytesIo(Box::new(copy)))))
            }
            HeapReadOutput::ByteArray(bytes) => bytes.allocate_copy(vm),
            // `Context.__copy__`: the same settings and flags in a new object.
            HeapReadOutput::DecimalContext(context) => {
                let settings = *context.get(vm.heap);
                Ok(Value::allocate(settings, vm.heap))
            }
            // A new adapter over the same validators, as pydantic's copy is.
            HeapReadOutput::TypeAdapter(adapter) => adapter.allocate_like(vm),
            _ => unreachable!("`classify` said this type is rebuilt, so `shallow_copy` must rebuild it"),
        },
    }
}

// ===========================================================================
// Deep copy
// ===========================================================================

/// Deep-copying, implemented by the heap types `copy.deepcopy` rebuilds.
///
/// Used for [`Copyability::Rebuilt`] and [`Copyability::ShallowShared`] values.
/// If an implementation fills an empty shell, memoize it before copying children
/// so recursive references resolve to it, and keep it in a [`DropGuard`] until filling succeeds.
pub(crate) trait PyDeepCopy<'h> {
    /// Returns a new object holding deep copies of everything this one holds.
    ///
    /// `source` is the `Value` being copied — the memo key, and what a type
    /// that turns out not to need rebuilding hands back unchanged.
    fn py_deep_copy(&self, source: &Value, memo: &mut Memo, vm: &mut VM<'h>) -> RunResult<Value>;
}

/// Returns a deep copy of `value`, reusing anything this pass already copied.
///
/// The memo is what makes a graph that reaches the same object twice — itself
/// included — copy to a graph with the same sharing.
///
/// The whole walk runs inside one call, past no instruction checkpoint, so
/// every fill loop polls the duration limit as the container iterators do.
pub(crate) fn deep_copy(source: &Value, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<Value> {
    let Value::Ref(id) = source else {
        return Ok(source.clone_with_heap(vm.heap));
    };
    let id = *id;
    if let Some(hit) = memo.get(source, vm)? {
        return Ok(hit);
    }
    // One level per step, as every other Rust-side walk charges. A step costs
    // ~770 bytes of native stack for a list and ~1.1 KiB for a dict or an
    // instance, so a limit's worth of the latter exceeds a wasm worker's 1 MiB
    // — the same exposure `py_eq` and `py_repr` have, and the same fix (a
    // smaller `RunError`). See `tests/copy_module.rs`.
    let mut guard = vm.recursion_guard()?;
    let vm = &mut *guard;
    // Dispatched here rather than in a function of its own: every frame live
    // across the recursion is paid once per level of nesting. `classify`
    // returns before the recursion, so its frame is not one of them.
    let mut replace_memo = false;
    let rebound = memo
        .rebinding()
        .and_then(|under| rebound_copy(id, source, under, memo, vm));
    let copy = if let Some(copy) = rebound {
        copy
    } else {
        match classify(&vm.heap.read(id), vm) {
            Copyability::Shared => Ok(source.clone_with_heap(vm.heap)),
            Copyability::Refused => Err(cannot_copy(source, vm)),
            Copyability::Rebuilt | Copyability::ShallowShared => match vm.heap.read(id) {
                HeapReadOutput::Object(_) => Ok(Value::allocate(Object, vm.heap)),
                HeapReadOutput::List(list) => list.py_deep_copy(source, memo, vm),
                HeapReadOutput::Dict(dict) => dict.py_deep_copy(source, memo, vm),
                HeapReadOutput::Deque(deque) => deque.py_deep_copy(source, memo, vm),
                HeapReadOutput::Set(set) => set.py_deep_copy(source, memo, vm),
                HeapReadOutput::FrozenSet(frozen) => frozen.py_deep_copy(source, memo, vm),
                HeapReadOutput::Instance(instance) => instance.py_deep_copy(source, memo, vm),
                HeapReadOutput::Tuple(tuple) => tuple.py_deep_copy(source, memo, vm),
                HeapReadOutput::NamedTuple(named) => named.py_deep_copy(source, memo, vm),
                HeapReadOutput::BoundMethod(bound) => bound.py_deep_copy(source, memo, vm),
                HeapReadOutput::Super(proxy) => {
                    // Copying the receiver can memoize an inner proxy; CPython replaces it with the outer copy.
                    replace_memo = true;
                    proxy.py_deep_copy(source, memo, vm)
                }
                HeapReadOutput::Partial(partial) => partial.py_deep_copy(source, memo, vm),
                HeapReadOutput::Random(random) => random.py_deep_copy(source, memo, vm),
                // A stream holds no references, so its deep copy is its shallow one.
                HeapReadOutput::StringIo(_) | HeapReadOutput::BytesIo(_) => shallow_copy(source, vm),
                HeapReadOutput::ByteArray(bytes) => bytes.allocate_copy(vm),
                // A context holds no references, so its deep copy is its shallow one.
                HeapReadOutput::DecimalContext(context) => {
                    let settings = *context.get(vm.heap);
                    Ok(Value::allocate(settings, vm.heap))
                }
                // A new adapter over the same validators: pydantic copies the
                // adapter's attributes, and Monty's validators hold nothing mutable.
                HeapReadOutput::TypeAdapter(adapter) => adapter.allocate_like(vm),
                _ => unreachable!("`classify` said this type is rebuilt, so `deep_copy` must rebuild it"),
            },
        }
    }?;
    // CPython only memoizes a copy that is a new object ("if y is not x").
    if same_object(source, &copy) {
        Ok(copy)
    } else {
        let result = if replace_memo {
            memo.insert(source, &copy, vm)
        } else {
            memo.insert_if_absent(source, &copy, vm)
        };
        match result {
            Ok(()) => Ok(copy),
            Err(e) => {
                copy.drop_with(vm);
                Err(e)
            }
        }
    }
}

// ===========================================================================
// Classification
// ===========================================================================

/// What `copy` does with a heap type.
///
/// [`classify`] is the one exhaustive match over `HeapReadOutput`, so a new
/// heap type is a compile error there until someone picks a variant here,
/// rather than falling into "cannot pickle" because nobody looked.
enum Copyability {
    /// Rebuilt by both passes. The caller matches the type again, because only
    /// its own arm holds the typed handle a rebuild needs.
    Rebuilt,
    /// Shared by both passes. Values CPython shares too, so rebuilding one
    /// would be the divergence — its `_copy_atomic_types` set.
    Shared,
    /// Shared by `copy` and rebuilt by `deepcopy`.
    ShallowShared,
    /// Refused, with the `TypeError` CPython's pickler raises.
    Refused,
}

/// Decides what the two passes do with a heap value.
fn classify<'h>(output: &HeapReadOutput<'h>, vm: &VM<'h>) -> Copyability {
    match output {
        HeapReadOutput::BoundMethod(method)
            if matches!(method.get(vm.heap).func, Value::NativeMethod(native)
                if !BuiltinDescriptor::is_wrapper_type(native.owner)) =>
        {
            Copyability::Shared
        }
        HeapReadOutput::Object(_)
        | HeapReadOutput::List(_)
        | HeapReadOutput::Dict(_)
        | HeapReadOutput::Set(_)
        | HeapReadOutput::Deque(_)
        | HeapReadOutput::NamedTuple(_)
        | HeapReadOutput::Instance(_)
        | HeapReadOutput::BoundMethod(_)
        | HeapReadOutput::Partial(_)
        | HeapReadOutput::ByteArray(_)
        | HeapReadOutput::Random(_)
        | HeapReadOutput::StringIo(_)
        | HeapReadOutput::BytesIo(_)
        | HeapReadOutput::TypeAdapter(_)
        | HeapReadOutput::DecimalContext(_) => Copyability::Rebuilt,
        HeapReadOutput::Tuple(_) | HeapReadOutput::FrozenSet(_) | HeapReadOutput::Super(_) => Copyability::ShallowShared,
        // CPython's cache wrappers share their state through both copy operations.
        HeapReadOutput::LruCache(_) => Copyability::Shared,
        HeapReadOutput::BuiltinDescriptor(d) => {
            if d.get(vm.heap).kind() == Type::Property { Copyability::Shared } else { Copyability::Refused }
        }
        // Leaves and immutable containers Monty can never mutate, so a copy
        // that shared them is indistinguishable from one that rebuilt them.
        HeapReadOutput::Str(_)
        | HeapReadOutput::Bytes(_)
        | HeapReadOutput::LongInt(_)
        | HeapReadOutput::Complex(_)
        | HeapReadOutput::Decimal(_)
        | HeapReadOutput::Range(_)
        | HeapReadOutput::Slice(_)
        | HeapReadOutput::Code(_)
        | HeapReadOutput::RePattern(_)
        | HeapReadOutput::ReMatch(_)
        | HeapReadOutput::Exception(_)
        | HeapReadOutput::Date(_)
        | HeapReadOutput::Time(_)
        | HeapReadOutput::DateTime(_)
        | HeapReadOutput::TimeDelta(_)
        | HeapReadOutput::TimeZone(_)
        | HeapReadOutput::Path(_)
        // Classes and functions. A `def`/`lambda` only reaches the heap once
        // it captures an enclosing scope or evaluates a default; a plain one
        // is a `Value::Function` and never gets here. Their state is mutable
        // (`nonlocal`, class attributes) but CPython shares them anyway, so
        // rebuilding would be the divergence.
        | HeapReadOutput::Class(_)
        | HeapReadOutput::NamedTupleClass(_)
        | HeapReadOutput::HostClassType(_)
        | HeapReadOutput::Closure(_)
        | HeapReadOutput::DataclassMethod(_)
        // Type forms: `list[int]` and `int | None`. Nothing can mutate one, so
        // sharing is visible only to `is` — CPython rebuilds them through
        // `operator.getitem`, see `limitations/copy.md`.
        | HeapReadOutput::GenericAlias(_)
        | HeapReadOutput::Union(_)
        // A PEP 695 alias is immutable apart from the `__value__` it memoizes
        // once, and CPython has no `__copy__` for one either. A template and
        // its interpolations are immutable outright.
        | HeapReadOutput::TypeAliasType(_)
        | HeapReadOutput::Template(_)
        | HeapReadOutput::Interpolation(_)
        | HeapReadOutput::ForwardRef(_)
        | HeapReadOutput::FunctionDefaults(_) => Copyability::Shared,
        // Refused, with the `TypeError` CPython's pickler raises. Views and
        // iterators are positions into something else; the rest are host
        // objects or interpreter internals with no Python-visible
        // constructor to rebuild them from. A `HostClass` is the clearest of
        // those: its identity belongs to the host, so a rebuilt one would
        // answer lazy attribute reads through the very object it was supposed
        // to be detached from. See `limitations/copy.md` for the cases where
        // CPython manages to copy one of these and Monty does not.
        HeapReadOutput::HostClass(_)
        | HeapReadOutput::HashObject(_)
        | HeapReadOutput::ContextVar(_)
        | HeapReadOutput::ContextVarToken(_)
        | HeapReadOutput::EventLoop(_)
        | HeapReadOutput::DictKeysView(_)
        | HeapReadOutput::DictItemsView(_)
        | HeapReadOutput::DictValuesView(_)
        | HeapReadOutput::ListIterator(_)
        | HeapReadOutput::DequeIterator(_)
        | HeapReadOutput::TupleIterator(_)
        | HeapReadOutput::StringIterator(_)
        | HeapReadOutput::BytesIterator(_)
        | HeapReadOutput::RangeIterator(_)
        | HeapReadOutput::DictKeyIterator(_)
        | HeapReadOutput::DictItemIterator(_)
        | HeapReadOutput::DictValueIterator(_)
        | HeapReadOutput::SetIterator(_)
        | HeapReadOutput::SequenceIterator(_)
        | HeapReadOutput::CallableIterator(_)
        | HeapReadOutput::MapFilter(_)
        | HeapReadOutput::Generator(_)
        | HeapReadOutput::DirScan(_)
        | HeapReadOutput::Itertools(_)
        | HeapReadOutput::Csv(_)
        | HeapReadOutput::Module(_)
        | HeapReadOutput::GatherFuture(_)
        | HeapReadOutput::ExternalFuture(_)
        | HeapReadOutput::Task(_)
        | HeapReadOutput::WaitFuture(_)
        | HeapReadOutput::OpenFile(_)
        | HeapReadOutput::ExtFunction(_)
        | HeapReadOutput::Cell(_)
        | HeapReadOutput::DataclassField(_)
        | HeapReadOutput::DataclassParams(_)
        | HeapReadOutput::DecimalSignalDict(_)
        | HeapReadOutput::DecimalContextManager(_) => Copyability::Refused,
    }
}

/// Fills an instance copy's `__dict__` from the original's, going
/// through the attribute dict rather than `setattr` so frozen ones can be
/// rebuilt — the bypass CPython's `__dict__.update` is.
pub(crate) fn deep_copy_attrs(
    source_id: HeapId,
    copy_id: HeapId,
    source: &Value,
    memo: &mut Memo,
    vm: &mut VM<'_>,
) -> RunResult<Value> {
    let mut guard = DropGuard::new(Value::Ref(copy_id), vm);
    let (copy, vm) = guard.as_parts_mut();
    memo.insert(source, copy, vm)?;
    let expected_len = attrs(source_id, vm).len();
    // Preflighted whole, for the reason the dict copy is: the loop below
    // rejects a resize rather than following it, so this is the final width.
    vm.heap
        .tracker()
        .check_allocation(expected_len.saturating_mul(2 * VALUE_SIZE))?;
    // `__dict__` is a dict, and CPython copies it by iterating it.
    let mut cursor = TableCursor::new(expected_len);
    for index in 0.. {
        let (_, vm) = guard.as_parts_mut();
        vm.heap.tracker().check_time_every(index)?;
        let Some((key, value)) = attrs(source_id, vm).clone_next_pair(&mut cursor, vm.heap)? else {
            break;
        };
        let (key_copy, value_copy) = deep_copy_pair(key, value, memo, vm)?;
        let HeapReadOutput::Instance(instance) = vm.heap.read(copy_id) else {
            unreachable!("caller allocated an instance")
        };
        let replaced = instance.attrs_mut().set(key_copy, value_copy, vm)?;
        if let Some(replaced) = replaced {
            replaced.drop_with(vm);
        }
    }
    let (copy, _) = guard.into_parts();
    Ok(copy)
}

/// Deep-copies the items of an immutable container before allocating the copy.
pub(crate) fn deep_copy_slots<'h, Slots>(
    len: usize,
    memo: &mut Memo,
    vm: &mut VM<'h>,
    with_capacity: impl FnOnce(usize) -> Slots,
    mut clone_item: impl FnMut(usize, &mut VM<'h>) -> Value,
) -> RunResult<Slots>
where
    Slots: Extend<Value> + DropWithContext<VM<'h>>,
{
    vm.heap.tracker().check_allocation(len.saturating_mul(VALUE_SIZE))?;
    let mut guard = DropGuard::new(with_capacity(len), vm);
    for index in 0..len {
        let (copied, vm) = guard.as_parts_mut();
        vm.heap.tracker().check_time_every(index)?;
        let item = clone_item(index, vm);
        let result = deep_copy(&item, memo, vm);
        item.drop_with(vm);
        // drop-lint: ignore call std::iter::Once<value::Value> — TODO: triage refcount finding.
        copied.extend(once(result?));
    }
    let (copied, _) = guard.into_parts();
    Ok(copied)
}

/// Deep-copies an owned key and value, releasing both either way.
pub(crate) fn deep_copy_pair(key: Value, value: Value, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<(Value, Value)> {
    let key_copy = deep_copy(&key, memo, vm);
    key.drop_with(vm);
    let key_copy = match key_copy {
        Ok(key_copy) => key_copy,
        Err(e) => {
            value.drop_with(vm);
            return Err(e);
        }
    };
    let value_copy = deep_copy(&value, memo, vm);
    value.drop_with(vm);
    match value_copy {
        Ok(value_copy) => Ok((key_copy, value_copy)),
        Err(e) => {
            key_copy.drop_with(vm);
            Err(e)
        }
    }
}

// ===========================================================================
// Made again under another namespace
// ===========================================================================

/// The one rule `monty.rebound` adds to a deep copy: what was made under the globals dict
/// `source` is made again under `target`. Both are borrowed for the pass; the caller holds them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rebinding {
    /// The `exec()` / `eval()` globals dict the originals were made under.
    pub(crate) source: HeapId,
    /// The dict the copies are made under.
    pub(crate) target: HeapId,
}

/// `monty.rebound(x, source, target, memo)`: a deep copy of `x` in which what was made under
/// `source` is made again under `target`.
pub(crate) fn rebound(x: &Value, under: Rebinding, memo: Value, vm: &mut VM<'_>) -> RunResult<Value> {
    let mut memo = Memo::new(memo, vm)?;
    memo.under = Some(under);
    let mut guard = DropGuard::new(memo, vm);
    let (memo, vm) = guard.as_parts_mut();
    deep_copy(x, memo, vm)
}

/// What `monty.rebound` does other than `copy.deepcopy`, or `None` for a value it copies the
/// same way.
///
/// What was made under the source dict is made again under the target, a cell that a closure
/// made again takes is made again with it, a descriptor over a function made again is made again,
/// and what a session has one of is shared, as every namespace of the session shares it: a
/// module, an object or a function of the host, and the reports of a dataclass, its fields and its
/// options. `copy.deepcopy` refuses those last ones, as CPython's pickler does.
fn rebound_copy(
    id: HeapId,
    source: &Value,
    under: Rebinding,
    memo: &mut Memo,
    vm: &mut VM<'_>,
) -> Option<RunResult<Value>> {
    Some(match vm.heap.read(id) {
        HeapReadOutput::Class(class) if class.get(vm.heap).globals() == Some(under.source) => {
            class_rebound(id, source, under.target, memo, vm)
        }
        HeapReadOutput::Closure(closure) if closure.get(vm.heap).globals == Some(under.source) => {
            closure_rebound(id, source, under.target, memo, vm)
        }
        HeapReadOutput::FunctionDefaults(function) if function.get(vm.heap).globals == Some(under.source) => {
            function_rebound(id, under.target, memo, vm)
        }
        HeapReadOutput::BuiltinDescriptor(descriptor)
            if BuiltinDescriptor::is_wrapper_type(descriptor.get(vm.heap).kind()) =>
        {
            descriptor_rebound(id, source, memo, vm)
        }
        HeapReadOutput::Cell(_) => cell_rebound(id, source, memo, vm),
        HeapReadOutput::Module(_)
        | HeapReadOutput::HostClass(_)
        | HeapReadOutput::ExtFunction(_)
        | HeapReadOutput::DataclassField(_)
        | HeapReadOutput::DataclassParams(_) => Ok(source.clone_with_heap(vm.heap)),
        _ => return None,
    })
}

/// Takes the heap id out of an owned reference and leaves nothing in its place: the holder of the
/// id owns the reference from now on.
pub(crate) fn owned_id(value: &mut Value) -> HeapId {
    let id = value.ref_id().expect("an owned reference to a heap object");
    #[cfg(feature = "memory-model-checks")]
    value.dec_ref_forget();
    #[cfg(not(feature = "memory-model-checks"))]
    {
        *value = Value::Undefined;
    }
    id
}

/// An owned reference to a heap object, for a walk that starts from an id.
pub(crate) fn held(id: HeapId, vm: &VM<'_>) -> Value {
    vm.heap.inc_ref(id);
    Value::Ref(id)
}

/// A deep copy of the class `id`, as an owned id: the class made again when it was made under
/// the source dict, else the class itself.
fn class_copy(id: HeapId, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<HeapId> {
    let class = held(id, vm);
    let copied = deep_copy(&class, memo, vm);
    class.drop_with(vm);
    Ok(owned_id(&mut copied?))
}

/// A function made under the source dict, made again under the target: the same definition over
/// deep copies of its defaults.
fn function_rebound(id: HeapId, target: HeapId, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<Value> {
    let (func_id, len) = match vm.heap.get(id) {
        HeapData::FunctionDefaults(function) => (function.func_id, function.defaults.len()),
        _ => unreachable!("caller checked the type"),
    };
    let defaults = deep_copy_slots(len, memo, vm, Vec::with_capacity, |index, vm| match vm.heap.get(id) {
        HeapData::FunctionDefaults(function) => function.defaults[index].clone_with_heap(vm.heap),
        _ => unreachable!("caller checked the type"),
    })?;
    vm.heap.inc_ref(target);
    let copy = FunctionDefaults {
        func_id,
        defaults,
        globals: Some(target),
    };
    Ok(Value::allocate(copy, vm.heap))
}

/// A closure made under the source dict, made again under the target: the same definition over
/// cells of its own and deep copies of its defaults.
///
/// The copy is memoized before its new cells are filled, so a cell that holds the closure, which a
/// function that names itself has, resolves to the copy; a cell this pass copied already, one two
/// closures share, is shared by their copies the same way.
fn closure_rebound(id: HeapId, source: &Value, target: HeapId, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<Value> {
    let (func_id, originals, len) = match vm.heap.get(id) {
        HeapData::Closure(closure) => (closure.func_id, closure.cells.to_vec(), closure.defaults.len()),
        _ => unreachable!("caller checked the type"),
    };
    let mut cells = DropGuard::new(Vec::with_capacity(originals.len()), vm);
    let mut fresh = Vec::new();
    for original in &originals {
        let (held_cells, vm) = cells.as_parts_mut();
        let (shell, made) = cell_shell(*original, memo, vm)?;
        held_cells.push(Value::Ref(shell));
        if made {
            fresh.push((*original, shell));
        }
    }
    let defaults = {
        let (_, vm) = cells.as_parts_mut();
        deep_copy_slots(len, memo, vm, Vec::with_capacity, |index, vm| match vm.heap.get(id) {
            HeapData::Closure(closure) => closure.defaults[index].clone_with_heap(vm.heap),
            _ => unreachable!("caller checked the type"),
        })?
    };
    let (cells, vm) = cells.into_parts();
    vm.heap.inc_ref(target);
    let copy = Closure {
        func_id,
        cells: cells.into_iter().map(|mut one| owned_id(&mut one)).collect(),
        defaults: defaults.into_boxed_slice(),
        globals: Some(target),
    };
    let mut guard = DropGuard::new(Value::allocate(copy, vm.heap), vm);
    let (copy, vm) = guard.as_parts_mut();
    memo.insert(source, copy, vm)?;
    for (original, shell) in fresh {
        let (_, vm) = guard.as_parts_mut();
        cell_fill(original, shell, memo, vm)?;
    }
    Ok(guard.into_inner())
}

/// The copy this pass has of a cell, or a new empty one memoized for it, as an owned reference,
/// and whether it is new and so the caller's to fill.
fn cell_shell(cell: HeapId, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<(HeapId, bool)> {
    let original = held(cell, vm);
    defer_drop!(original, vm);
    if let Some(mut hit) = memo.get(original, vm)? {
        return Ok((owned_id(&mut hit), false));
    }
    let mut copy = DropGuard::new(Value::allocate(CellValue(Value::Undefined), vm.heap), vm);
    let (held_copy, vm) = copy.as_parts_mut();
    memo.insert(original, held_copy, vm)?;
    // The memo took a reference of its own; the allocation's is the caller's.
    Ok((owned_id(&mut copy.into_inner()), true))
}

/// Fills the empty copy of a cell with a deep copy of what the original holds.
fn cell_fill(original: HeapId, shell: HeapId, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<()> {
    let value = match vm.heap.get(original) {
        HeapData::Cell(cell) => cell.0.clone_with_heap(vm.heap),
        _ => unreachable!("caller checked the type"),
    };
    let copied = deep_copy(&value, memo, vm);
    value.drop_with(vm);
    let copied = copied?;
    let HeapReadOutput::Cell(cell) = vm.heap.read(shell) else {
        unreachable!("the shell was allocated as a cell")
    };
    // The shell held `Undefined`, which owns nothing.
    cell.get_mut(vm.heap).0 = copied;
    Ok(())
}

/// A cell reached on its own, made again: a new cell over a deep copy of what it holds, memoized
/// before the copy so a cell that reaches itself resolves to the copy.
fn cell_rebound(id: HeapId, source: &Value, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<Value> {
    let copy = Value::allocate(CellValue(Value::Undefined), vm.heap);
    let shell = copy.ref_id().expect("a cell is heap allocated");
    let mut guard = DropGuard::new(copy, vm);
    let (copy, vm) = guard.as_parts_mut();
    memo.insert(source, copy, vm)?;
    cell_fill(id, shell, memo, vm)?;
    Ok(guard.into_inner())
}

/// A class made under the source dict, made again under the target: the same name over a
/// namespace copied deep, over a metaclass and bases copied the same way, so that a class of the
/// source which another inherits is made again with it. The shell is memoized before its
/// namespace is copied, so a member that holds the class resolves to the copy.
fn class_rebound(id: HeapId, source: &Value, target: HeapId, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<Value> {
    let (metaclass, originals) = match vm.heap.get(id) {
        HeapData::Class(class) => (class.metaclass_id(), class.bases().to_vec()),
        _ => unreachable!("caller checked the type"),
    };
    // The bases are held as values until the class owns them, so an error frees them.
    let mut bases = DropGuard::new(Vec::with_capacity(originals.len()), vm);
    for original in originals {
        let (held_bases, vm) = bases.as_parts_mut();
        held_bases.push(match original {
            OwnedTypeRef::Native(ty) => Value::from(ty),
            OwnedTypeRef::Class(base) => Value::Ref(class_copy(base, memo, vm)?),
        });
    }
    let (held_bases, vm) = bases.as_parts_mut();
    let borrowed: Vec<TypeRef> = held_bases.iter().map(base_type).collect();
    let mro = linearize(&borrowed, vm)?;
    let metaclass = metaclass.map(|meta| class_copy(meta, memo, vm)).transpose()?;
    let (held_bases, vm) = bases.into_parts();
    let bases = borrowed
        .into_iter()
        .zip(held_bases)
        .map(|(base, mut held)| match base {
            TypeRef::Native(ty) => OwnedTypeRef::Native(ty),
            TypeRef::Class(_) => OwnedTypeRef::Class(owned_id(&mut held)),
        })
        .collect();
    vm.heap.inc_ref(target);
    let name = match vm.heap.get(id) {
        HeapData::Class(class) => class.name().clone_with_heap(vm.heap),
        _ => unreachable!("caller checked the type"),
    };
    let shell = Class::with_bases(name, Dict::new(), metaclass, bases, mro.into(), Some(target), vm.heap);
    let copy = Value::allocate(shell, vm.heap);
    let copy_id = copy.ref_id().expect("a class is heap allocated");
    let mut guard = DropGuard::new(copy, vm);
    let (copy, vm) = guard.as_parts_mut();
    memo.insert(source, copy, vm)?;
    let expected_len = class_namespace(id, vm).len();
    vm.heap
        .tracker()
        .check_allocation(expected_len.saturating_mul(2 * VALUE_SIZE))?;
    // The namespace is a dict, copied by iterating it, as `__dict__` is.
    let mut cursor = TableCursor::new(expected_len);
    for index in 0.. {
        let (_, vm) = guard.as_parts_mut();
        vm.heap.tracker().check_time_every(index)?;
        let Some((key, value)) = class_namespace(id, vm).clone_next_pair(&mut cursor, vm.heap)? else {
            break;
        };
        let (key_copy, value_copy) = deep_copy_pair(key, value, memo, vm)?;
        let HeapReadOutput::Class(class) = vm.heap.read(copy_id) else {
            unreachable!("the shell was allocated as a class")
        };
        if let Some(replaced) = class.set_attr(key_copy, value_copy, vm)? {
            replaced.drop_with(vm);
        }
    }
    Ok(guard.into_inner())
}

/// The type a base held as a value is: a class copy or a native type.
fn base_type(base: &Value) -> TypeRef {
    match base {
        Value::Ref(id) => TypeRef::Class(*id),
        Value::Builtin(Builtins::Type(ty)) => TypeRef::Native(*ty),
        _ => unreachable!("a base is a class or a native type"),
    }
}

/// Borrows a class's member namespace.
fn class_namespace<'a>(id: HeapId, vm: &'a VM<'_>) -> &'a Dict {
    match vm.heap.get(id) {
        HeapData::Class(class) => class.namespace(),
        _ => unreachable!("caller checked the type"),
    }
}

/// A `property`, `classmethod` or `staticmethod` made again over the functions it wraps made
/// again, and shared when none of them is.
fn descriptor_rebound(id: HeapId, source: &Value, memo: &mut Memo, vm: &mut VM<'_>) -> RunResult<Value> {
    let wrapped: Vec<Value> = match descriptor(id, vm) {
        BuiltinDescriptor::Property { fget, fset, fdel, .. } => [fget, fset, fdel]
            .iter()
            .map(|value| value.clone_with_heap(vm.heap))
            .collect(),
        BuiltinDescriptor::ClassMethod(function) | BuiltinDescriptor::StaticMethod(function) => {
            vec![function.clone_with_heap(vm.heap)]
        }
        BuiltinDescriptor::Accessor { .. } => unreachable!("caller checked the type"),
    };
    defer_drop!(wrapped, vm);
    let copies = deep_copy_slots(wrapped.len(), memo, vm, Vec::with_capacity, |index, vm| {
        wrapped[index].clone_with_heap(vm.heap)
    })?;
    if copies
        .iter()
        .zip(wrapped.iter())
        .all(|(copy, original)| same_object(copy, original))
    {
        copies.drop_with(vm);
        return Ok(source.clone_with_heap(vm.heap));
    }
    let mut copies = copies.into_iter();
    let mut next = || copies.next().expect("one copy for each wrapped function");
    let copy = match descriptor(id, vm) {
        BuiltinDescriptor::Property { doc, name, .. } => BuiltinDescriptor::Property {
            fget: next(),
            fset: next(),
            fdel: next(),
            doc: doc.clone_with_heap(vm.heap),
            name: name.as_ref().map(|name| name.clone_with_heap(vm.heap)),
        },
        BuiltinDescriptor::ClassMethod(_) => BuiltinDescriptor::ClassMethod(next()),
        _ => BuiltinDescriptor::StaticMethod(next()),
    };
    Ok(Value::allocate(copy, vm.heap))
}

/// Borrows a builtin descriptor.
fn descriptor<'a>(id: HeapId, vm: &'a VM<'_>) -> &'a BuiltinDescriptor {
    match vm.heap.get(id) {
        HeapData::BuiltinDescriptor(descriptor) => descriptor,
        _ => unreachable!("caller checked the type"),
    }
}

// ===========================================================================
// The memo
// ===========================================================================

/// One `deepcopy` pass's memo: CPython's `id(source) -> copy` dict, plus the
/// sources it has seen.
///
/// Sources are pinned for the whole pass because heap ids are recycled: one
/// dying mid-pass would let a later object inherit its id, and its entry.
pub(crate) struct Memo {
    /// The memo dict — the caller's when they passed one, else freshly made.
    dict: Value,
    /// Every source visited this pass, keeping their ids unique.
    keep_alive: Vec<Value>,
    /// What this pass makes again under another namespace, for a pass that `monty.rebound` runs;
    /// `None` for `copy.deepcopy`.
    under: Option<Rebinding>,
}

impl Memo {
    /// `None` allocates a fresh dict; a caller's dict is adopted, so they see
    /// what the pass recorded.
    fn new(memo: Value, vm: &mut VM<'_>) -> RunResult<Self> {
        let dict = match memo {
            Value::None => Value::allocate(Dict::new(), vm.heap),
            Value::Ref(id) if matches!(vm.heap.read(id), HeapReadOutput::Dict(_)) => memo,
            other => {
                let type_name = other.py_type_name(vm);
                other.drop_with(vm);
                return Err(ExcType::type_error(format!(
                    "deepcopy() memo must be a dict or None, not {type_name}"
                )));
            }
        };
        Ok(Self {
            dict,
            keep_alive: Vec::new(),
            under: None,
        })
    }

    /// What this pass makes again under another namespace, if it is one that does.
    pub(crate) fn rebinding(&self) -> Option<Rebinding> {
        self.under
    }

    /// Returns the copy this pass already made for `source`, if any.
    pub(crate) fn get(&self, source: &Value, vm: &mut VM<'_>) -> RunResult<Option<Value>> {
        let key = source.id().into_value(vm.heap);
        defer_drop!(key, vm);
        let HeapReadOutput::Dict(dict) = vm.heap.read(self.dict_id()) else {
            unreachable!("memo is a dict")
        };
        dict.dict_get(key, vm)
    }

    /// Records `copy` unless this pass already has an entry for `source`.
    ///
    /// Most rebuilt types memoize their own shell before filling it — they have
    /// to, or a cycle through a child would not terminate — so by the time
    /// [`deep_copy`] finishes, the entry usually exists. Whether it does is a
    /// per-call fact rather than a per-type one: an instance memoizes on the
    /// attribute-copy path but not when a `__deepcopy__` hook answered, and the
    /// hook's result still has to be recorded. Asking the memo covers both,
    /// where re-inserting would re-hash the key, drop the copy it displaced and
    /// pin the source a second time.
    fn insert_if_absent(&mut self, source: &Value, copy: &Value, vm: &mut VM<'_>) -> RunResult<()> {
        match self.get(source, vm)? {
            Some(existing) => {
                existing.drop_with(vm);
                Ok(())
            }
            None => self.insert(source, copy, vm),
        }
    }

    /// Records `copy` as the copy of `source`, and pins `source` for the pass.
    pub(crate) fn insert(&mut self, source: &Value, copy: &Value, vm: &mut VM<'_>) -> RunResult<()> {
        let key = source.id().into_value(vm.heap);
        let value = copy.clone_with_heap(vm.heap);
        let HeapReadOutput::Dict(dict) = vm.heap.read(self.dict_id()) else {
            unreachable!("memo is a dict")
        };
        if let Some(replaced) = dict.set(key, value, vm)? {
            replaced.drop_with(vm);
        }
        vm.heap.tracker().check_allocation(VALUE_SIZE)?;
        self.keep_alive.push(source.clone_with_heap(vm.heap));
        Ok(())
    }

    /// The memo dict as an owned value, for handing to `__deepcopy__`.
    pub(crate) fn dict_value(&self, vm: &VM<'_>) -> Value {
        self.dict.clone_with_heap(vm.heap)
    }

    fn dict_id(&self) -> HeapId {
        self.dict.ref_id().expect("memo dict is heap allocated")
    }
}

impl<C: ContainsHeap> DropWithContext<C> for Memo {
    fn drop_with(self, context: &mut C) {
        self.dict.drop_with(context);
        self.keep_alive.drop_with(context);
    }
}

// ===========================================================================
// Filling helpers
// ===========================================================================

/// Clones `len` items out of a container, preflighting the slot bytes.
///
/// Polls the clock as the deep-copy loops do: a shallow copy of a large
/// container reaches no instruction checkpoint between entering `copy.copy`
/// and returning, so without this the whole walk is invisible to the time
/// limits. The clones are guarded because that poll can now cut the
/// loop short with items already taken.
pub(crate) fn clone_items<'h>(
    len: usize,
    vm: &mut VM<'h>,
    mut clone_item: impl FnMut(usize, &mut VM<'h>) -> Value,
) -> RunResult<Vec<Value>> {
    vm.heap.tracker().check_allocation(len.saturating_mul(VALUE_SIZE))?;
    let mut guard = DropGuard::new(Vec::with_capacity(len), vm);
    for index in 0..len {
        let (items, vm) = guard.as_parts_mut();
        vm.heap.tracker().check_time_every(index)?;
        items.push(clone_item(index, vm));
    }
    Ok(guard.into_inner())
}

/// Clones an instance's `__dict__` entries, polling and guarded for the reason
/// [`clone_items`] is.
fn clone_attrs(id: HeapId, vm: &mut VM<'_>) -> RunResult<Vec<(Value, Value)>> {
    let len = attrs(id, vm).len();
    vm.heap
        .tracker()
        .check_allocation(len.saturating_mul(2).saturating_mul(VALUE_SIZE))?;
    let mut guard = DropGuard::new(Vec::with_capacity(len), vm);
    let (pairs, vm) = guard.as_parts_mut();
    // One borrow for the whole snapshot, so no user code can run under it.
    for (index, (key, value)) in attrs(id, vm).iter().enumerate() {
        vm.heap.tracker().check_time_every(index)?;
        pairs.push((key.clone_with_heap(vm.heap), value.clone_with_heap(vm.heap)));
    }
    Ok(guard.into_inner())
}

/// Borrows an instance's attribute dict.
fn attrs<'a>(id: HeapId, vm: &'a VM<'_>) -> &'a Dict {
    match vm.heap.get(id) {
        HeapData::Instance(instance) => instance.attrs(),
        _ => unreachable!("caller checked the type"),
    }
}

/// Moves owned `pairs` into a dict copy.
///
/// The iterator is guarded because `set` re-hashes each key, running a user
/// `__hash__` that can raise: the pairs the loop has not reached yet are still
/// owned here, and a plain `for` would drop them without releasing them.
///
/// That re-hashing also makes this the most expensive of the shallow-copy
/// loops — a wide dict spends hundreds of milliseconds here — so it polls the
/// clock as well; see `timeout_in_shallow_copy_fill_loop`. The poll runs
/// *before* each pair is taken from the iterator, so a timeout leaves every
/// remaining pair inside the guard; pulling first would strand the one in hand.
fn insert_pairs(dict_id: HeapId, pairs: Vec<(Value, Value)>, vm: &mut VM<'_>) -> RunResult<()> {
    let pairs = pairs.into_iter();
    defer_drop_mut!(pairs, vm);
    for index in 0.. {
        vm.heap.tracker().check_time_every(index)?;
        let Some((key, value)) = pairs.next() else {
            break;
        };
        let HeapReadOutput::Dict(dest) = vm.heap.read(dict_id) else {
            unreachable!("copy was allocated as a dict")
        };
        // `set` takes ownership of the pair and releases it on failure.
        if let Some(replaced) = dest.set(key, value, vm)? {
            replaced.drop_with(vm);
        }
    }
    Ok(())
}

/// Moves owned `pairs` into the `__dict__` of an instance copy, bypassing
/// `setattr` as [`deep_copy_attrs`] does. Guarded, and polled before the pull,
/// for the reasons [`insert_pairs`] is.
fn insert_attrs(id: HeapId, pairs: Vec<(Value, Value)>, vm: &mut VM<'_>) -> RunResult<()> {
    let pairs = pairs.into_iter();
    defer_drop_mut!(pairs, vm);
    for index in 0.. {
        vm.heap.tracker().check_time_every(index)?;
        let Some((key, value)) = pairs.next() else {
            break;
        };
        let HeapReadOutput::Instance(instance) = vm.heap.read(id) else {
            unreachable!("caller allocated an instance")
        };
        let replaced = instance.attrs_mut().set(key, value, vm)?;
        if let Some(replaced) = replaced {
            replaced.drop_with(vm);
        }
    }
    Ok(())
}

// ===========================================================================
// Small helpers
// ===========================================================================

/// Releases a half-built copy when filling it failed.
fn release_on_error(copy: Value, filled: RunResult<()>, vm: &mut VM<'_>) -> RunResult<Value> {
    match filled {
        Ok(()) => Ok(copy),
        Err(e) => {
            copy.drop_with(vm);
            Err(e)
        }
    }
}

/// Whether the two values are the same object (Python's `is`).
fn same_object(a: &Value, b: &Value) -> bool {
    a.id() == b.id()
}

/// The `TypeError` CPython's pickler raises for a type it cannot rebuild.
fn cannot_copy(value: &Value, vm: &VM<'_>) -> RunError {
    ExcType::type_error(format!("cannot pickle '{}' object", value.py_type_name(vm)))
}
