//! The state `BaseException` gives an instance of a Python class that inherits a
//! builtin exception, such as `class Refused(Exception)`.
//!
//! Such an instance is an ordinary [`Instance`](super::Instance) whose class
//! descends from a native exception type. CPython keeps its `args` and its chain
//! in slots rather than in `__dict__`, so they live here, beside the attribute
//! dict: `vars(exc)` stays empty and `exc.args` cannot be shadowed.

use std::{fmt::Write, mem};

use monty_macros::pyattrs;

use super::{List, PyTrait, Tuple};
use crate::{
    args::{ArgValues, FromArgs, KwargsValues},
    builtins::BuiltinsFunctions,
    bytecode::VM,
    defer_drop,
    exception_private::{ExcType, ExcTypeExt, ExceptionValue, RunResult},
    heap::{DropWithContext, Heap, HeapData, HeapId, HeapObjectRead, HeapReadOutput, HeapReader},
    intern::StaticStrings,
    py_attrs::PyAttrs,
    types::{instance::class_name, tuple::TupleVec},
    value::Value,
};

/// `args`, `__cause__`, `__context__` and `__suppress_context__` of an
/// instance of a class that inherits a builtin exception.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ExceptionSlots {
    /// Owned: always a tuple.
    #[serde(rename = "A")]
    args: Value,
    /// Owned: an exception or `None`, set by `raise ... from`.
    #[serde(rename = "C")]
    cause: Value,
    /// Owned: an exception or `None`, the one being handled when this was raised.
    #[serde(rename = "X")]
    context: Value,
    /// A `Value::Bool`, so a read borrows it like the other slots.
    #[serde(rename = "S")]
    suppress_context: Value,
}

/// The attribute names the slots answer.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ExceptionSlot {
    Args,
    Cause,
    Context,
    SuppressContext,
}

impl ExceptionSlot {
    /// The slot an attribute name reads or writes, if any.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        match name {
            "args" => Some(Self::Args),
            "__cause__" => Some(Self::Cause),
            "__context__" => Some(Self::Context),
            "__suppress_context__" => Some(Self::SuppressContext),
            _ => None,
        }
    }
}

impl ExceptionSlots {
    /// Slots holding `args` (an owned tuple) and an empty chain.
    pub(crate) fn new(args: Value) -> Self {
        Self {
            args,
            cause: Value::None,
            context: Value::None,
            suppress_context: Value::Bool(false),
        }
    }

    /// Borrows the value of `slot`.
    pub(crate) fn get(&self, slot: ExceptionSlot) -> &Value {
        match slot {
            ExceptionSlot::Args => &self.args,
            ExceptionSlot::Cause => &self.cause,
            ExceptionSlot::Context => &self.context,
            ExceptionSlot::SuppressContext => &self.suppress_context,
        }
    }

    /// The `__context__` exception, borrowed.
    pub(crate) fn context(&self) -> Option<HeapId> {
        self.context.ref_id()
    }

    /// Stores `value` (owned) in `slot`, answering the previous value for the caller to release.
    /// Writing `__cause__` also sets `__suppress_context__`, as in CPython.
    pub(crate) fn replace(&mut self, slot: ExceptionSlot, value: Value) -> Value {
        let target = match slot {
            ExceptionSlot::Args => &mut self.args,
            ExceptionSlot::Cause => {
                self.suppress_context = Value::Bool(true);
                &mut self.cause
            }
            ExceptionSlot::Context => &mut self.context,
            ExceptionSlot::SuppressContext => &mut self.suppress_context,
        };
        mem::replace(target, value)
    }

    /// Releases every heap reference the slots own, for the instance being freed.
    pub(crate) fn py_dec_ref_ids(&mut self, stack: &mut Vec<HeapId>) {
        for value in [&mut self.args, &mut self.cause, &mut self.context] {
            value.py_dec_ref_ids(stack);
        }
    }

    /// `args` and each set link of the chain, as `(name, value)` pairs that the caller owns.
    /// A host sees no slot, so these cross beside the attributes of the instance.
    pub(crate) fn exported(&self, vm: &VM<'_>) -> Vec<(Value, Value)> {
        let chained = |value: &Value| !matches!(value, Value::None);
        [
            (StaticStrings::Args, &self.args, true),
            (StaticStrings::DunderCause, &self.cause, chained(&self.cause)),
            (StaticStrings::DunderContext, &self.context, chained(&self.context)),
            (
                StaticStrings::DunderSuppressContext,
                &self.suppress_context,
                matches!(self.suppress_context, Value::Bool(true)),
            ),
        ]
        .into_iter()
        .filter(|(_, _, set)| *set)
        .map(|(name, value, _)| {
            let name = Value::InternString(vm.interns.intern_static(name));
            (name, value.clone_with_heap(vm.heap))
        })
        .collect()
    }

    /// Every heap reference the slots own.
    pub(crate) fn child_ids(&self) -> impl Iterator<Item = HeapId> + '_ {
        [&self.args, &self.cause, &self.context]
            .into_iter()
            .filter_map(Value::ref_id)
    }
}

/// Checks `value` (owned) for `slot` and converts it to what the slot stores, as
/// `BaseException`'s setters do.
pub(crate) fn slot_value(slot: ExceptionSlot, value: Value, vm: &mut VM<'_>) -> RunResult<Value> {
    match slot {
        ExceptionSlot::Args => args_tuple(value, vm),
        ExceptionSlot::Cause | ExceptionSlot::Context if matches!(value, Value::None) => Ok(value),
        ExceptionSlot::Cause | ExceptionSlot::Context if is_exception_object(&value, vm.heap) => Ok(value),
        ExceptionSlot::Cause => {
            value.drop_with(vm);
            Err(ExcType::type_error(
                "exception cause must be None or derive from BaseException",
            ))
        }
        ExceptionSlot::Context => {
            value.drop_with(vm);
            Err(ExcType::type_error(
                "exception context must be None or derive from BaseException",
            ))
        }
        ExceptionSlot::SuppressContext if matches!(value, Value::Bool(_)) => Ok(value),
        ExceptionSlot::SuppressContext => {
            value.drop_with(vm);
            Err(ExcType::type_error("attribute value type must be bool"))
        }
    }
}

/// Stores each `(name, value)` pair (owned) in the slot its name reads, for the exception
/// instance `id`, as `setattr` would; each pair's name must be a slot name.
pub(crate) fn fill_slots(id: HeapId, pairs: Vec<(Value, Value)>, vm: &mut VM<'_>) -> RunResult<()> {
    let mut failed = None;
    for (name, value) in pairs {
        let slot = name
            .as_str(vm)
            .and_then(ExceptionSlot::from_name)
            .expect("each pair is named by a slot");
        name.drop_with(vm);
        if failed.is_some() {
            value.drop_with(vm);
            continue;
        }
        match slot_value(slot, value, vm) {
            Ok(value) => {
                let HeapReadOutput::Instance(object) = vm.heap.read(id) else {
                    unreachable!("fill_slots takes an instance")
                };
                let previous = object
                    .get_mut(vm.heap)
                    .exception_mut()
                    .expect("an exception instance has slots")
                    .replace(slot, value);
                previous.drop_with(vm);
            }
            Err(error) => failed = Some(error),
        }
    }
    failed.map_or(Ok(()), Err)
}

/// `exc.args = value`: a tuple is kept, a list is copied into one.
fn args_tuple(value: Value, vm: &mut VM<'_>) -> RunResult<Value> {
    if value.get_as::<Tuple>(vm.heap).is_some() {
        return Ok(value);
    }
    defer_drop!(value, vm);
    match value.get_as::<List>(vm.heap) {
        Some(list) => {
            let items: TupleVec = list.items().map(|item| item.clone_with_heap(vm.heap)).collect();
            Ok(Tuple::allocate(items, vm.heap))
        }
        None => Err(ExcType::type_error(format!(
            "'{}' object is not iterable",
            value.py_type_name(vm)
        ))),
    }
}

/// The instance `value` names, when it is an instance of a class that inherits a builtin exception.
pub(crate) fn exception_instance(value: &Value, heap: &Heap) -> Option<HeapId> {
    value
        .ref_id()
        .filter(|&id| matches!(heap.get(id), HeapData::Instance(instance) if instance.exception().is_some()))
}

/// Whether `value` is an exception object: a native exception or an instance of a
/// class that inherits one.
pub(crate) fn is_exception_object(value: &Value, heap: &Heap) -> bool {
    value.ref_id().is_some_and(|id| match heap.get(id) {
        HeapData::Exception(_) => true,
        HeapData::Instance(instance) => instance.exception().is_some(),
        _ => false,
    })
}

/// The builtin exception that instances of the class `class_id` are raised as:
/// the first native exception type in its MRO.
pub(crate) fn class_builtin_exc(class_id: HeapId, heap: &Heap) -> Option<ExcType> {
    match heap.get(class_id) {
        HeapData::Class(class) => class
            .ancestors()
            .iter()
            .find_map(|ancestor| ancestor.native()?.exc_type()),
        _ => None,
    }
}

/// The positional arguments of a call as a new tuple, which
/// `BaseException.__new__` stores as `args`; keyword arguments are left to `__init__`.
pub(crate) fn positional_tuple(args: &ArgValues, heap: &HeapReader<'_>) -> Value {
    let items: TupleVec = match args {
        ArgValues::Empty | ArgValues::Kwargs(_) => TupleVec::new(),
        ArgValues::One(value) => [value.clone_with_heap(heap)].into_iter().collect(),
        ArgValues::Two(first, second) => [first.clone_with_heap(heap), second.clone_with_heap(heap)]
            .into_iter()
            .collect(),
        ArgValues::ArgsKargs { args, .. } => args.iter().map(|value| value.clone_with_heap(heap)).collect(),
    };
    Tuple::allocate(items, heap)
}

/// What `BaseException.__str__` makes of the exception `id`: its lone argument's
/// `str`, nothing at all, or the whole `args` tuple's `repr`.
///
/// Also the message a raise records, which is why it never runs a user `__str__`
/// of the exception class: see `limitations/exceptions.md`.
pub(crate) fn exception_message(id: HeapId, vm: &mut VM<'_>) -> RunResult<String> {
    let args = exception_args(id, vm);
    defer_drop!(args, vm);
    args_message(args, vm)
}

/// The message of an exception with this tuple of `args`, as [`exception_message`] says.
pub(crate) fn args_message(args: &Value, vm: &mut VM<'_>) -> RunResult<String> {
    let only = match args.get_as::<Tuple>(vm.heap).map(Tuple::as_slice) {
        Some([]) | None => return Ok(String::new()),
        Some([only]) => Some(only.clone_with_heap(vm.heap)),
        Some(_) => None,
    };
    let text = match only {
        Some(only) => {
            defer_drop!(only, vm);
            only.py_str(vm)?
        }
        None => args.py_repr(vm)?,
    };
    defer_drop!(text, vm);
    Ok(text.as_str(vm).expect("str and repr return str").to_owned())
}

/// `repr(exc)` for an instance of a class that inherits a builtin exception: the
/// class name applied to `args`, as `BaseException.__repr__` writes it.
pub(crate) fn exception_repr_fmt(id: HeapId, f: &mut impl Write, vm: &mut VM<'_>) -> RunResult<()> {
    let HeapData::Instance(instance) = vm.heap.get(id) else {
        unreachable!("exception_repr_fmt takes an instance")
    };
    let name = class_name(instance.class(), vm.heap, vm.interns).into_owned();
    let args = exception_args(id, vm);
    defer_drop!(args, vm);
    f.write_str(&name)?;
    f.write_char('(')?;
    let count = args.get_as::<Tuple>(vm.heap).map_or(0, |tuple| tuple.as_slice().len());
    for index in 0..count {
        if index > 0 {
            f.write_str(", ")?;
        }
        let item = args.get_as::<Tuple>(vm.heap).expect("args is a tuple").as_slice()[index].clone_with_heap(vm.heap);
        defer_drop!(item, vm);
        let text = item.py_repr(vm)?;
        defer_drop!(text, vm);
        f.write_str(text.as_str(vm).expect("repr returns str"))?;
    }
    Ok(f.write_char(')')?)
}

/// A new reference to the `args` tuple of the exception instance `id`.
fn exception_args(id: HeapId, vm: &VM<'_>) -> Value {
    match vm.heap.get(id) {
        HeapData::Instance(instance) => instance
            .exception()
            .expect("an exception instance has slots")
            .get(ExceptionSlot::Args)
            .clone_with_heap(vm.heap),
        _ => unreachable!("exception_args takes an instance"),
    }
}

/// The members `BaseException` provides to every exception class.
pub(crate) struct PyBaseExceptionImpl;

#[pyattrs]
impl<'h> PyAttrs<'h> for PyBaseExceptionImpl {
    type Receiver = HeapObjectRead<'h, ExceptionValue>;

    #[pyvalue(DunderInit)]
    fn __init__(_vm: &mut VM<'_>) -> Value {
        Value::from(BuiltinsFunctions::BaseExceptionInit)
    }
}

/// Arguments of `BaseException.__init__(self, /, *args)`.
#[derive(FromArgs)]
#[from_args(name = "BaseException.__init__")]
struct BaseExceptionInitArgs {
    #[from_args(pos_only, default)]
    instance: Option<Value>,
    #[from_args(varargs)]
    args: Vec<Value>,
    #[from_args(varkwargs)]
    kwargs: KwargsValues,
}

/// `BaseException.__init__(self, *args)`, reached through `super().__init__(...)`:
/// replaces `args`. A native exception keeps the message it was built with.
pub(crate) fn base_exception_init(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    let BaseExceptionInitArgs { instance, args, kwargs } = BaseExceptionInitArgs::from_args(args, vm)?;
    let keywords = !kwargs.is_empty();
    kwargs.drop_with(vm);
    let Some(instance) = instance else {
        args.drop_with(vm);
        return Err(ExcType::type_error(
            "descriptor '__init__' of 'BaseException' object needs an argument",
        ));
    };
    defer_drop!(instance, vm);
    let type_name = instance.py_type(vm).name(vm.heap, vm.interns).into_owned();
    if keywords {
        args.drop_with(vm);
        return Err(ExcType::type_error(format!("{type_name}() takes no keyword arguments")));
    }
    let args = Tuple::allocate(args.into_iter().collect(), vm.heap);
    match instance.ref_id().map(|id| (id, vm.heap.read(id))) {
        Some((_, HeapReadOutput::Instance(object))) if object.get(vm.heap).exception().is_some() => {
            let previous = object
                .get_mut(vm.heap)
                .exception_mut()
                .expect("checked")
                .replace(ExceptionSlot::Args, args);
            previous.drop_with(vm);
            Ok(Value::None)
        }
        Some((_, HeapReadOutput::Exception(_))) => {
            args.drop_with(vm);
            Ok(Value::None)
        }
        _ => {
            args.drop_with(vm);
            Err(ExcType::type_error(format!(
                "descriptor '__init__' requires a 'BaseException' object but received a '{type_name}'"
            )))
        }
    }
}
