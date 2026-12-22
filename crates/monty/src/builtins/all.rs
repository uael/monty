//! Implementation of the all() builtin function.

use crate::{
    args::ArgValues,
    bytecode::{CallResult, VM},
    defer_drop,
    exception_private::RunResult,
    frozen::FrozenFunction,
    types::PyTrait,
    value::Value,
};

/// Implementation of the all() builtin function.
///
/// Returns True if all elements of the iterable are true (or if the iterable is empty).
/// Short-circuits on the first falsy value.
/// A generator is read in [`ANY_ALL_SOURCE`](super::any::ANY_ALL_SOURCE).
pub fn builtin_all(vm: &mut VM<'_>, args: ArgValues) -> RunResult<CallResult> {
    let iterable = args.get_one_arg("all", vm.heap)?;
    if vm.is_unfinished_generator(&iterable) {
        return vm.call_frozen_exact(FrozenFunction::AnyAll, [iterable, Value::Bool(true)]);
    }
    defer_drop!(iterable, vm);
    let iter = iterable.py_iter(vm)?.require_synchronous(vm)?;
    defer_drop!(iter, vm);
    let mut iter = iter.read(vm);

    while let Some(item) = iter.py_next(vm)? {
        defer_drop!(item, vm);
        if !item.py_bool_sync(vm)? {
            return Ok(CallResult::Value(Value::Bool(false)));
        }
    }

    Ok(CallResult::Value(Value::Bool(true)))
}
