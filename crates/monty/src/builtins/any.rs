//! Implementation of the any() builtin function.

use crate::{
    args::ArgValues,
    bytecode::{CallResult, VM},
    defer_drop,
    exception_private::RunResult,
    frozen::FrozenFunction,
    types::PyTrait,
    value::Value,
};

/// Reads a generator for `any()` (`all` false) or `all()` (`all` true) on the VM's own
/// loop, one value at a time, and stops at the value that decides, so a call to the
/// host in the generator's body suspends the run and the generator keeps the rest.
pub(crate) const ANY_ALL_SOURCE: &str = r"
def __monty_any_all(generator, all):
    for item in generator:
        if all:
            if not item:
                return False
        elif item:
            return True
    return all
";

/// Implementation of the any() builtin function.
///
/// Returns True if any element of the iterable is true.
/// Returns False for an empty iterable. Short-circuits on the first truthy value.
/// A generator is read in [`ANY_ALL_SOURCE`].
pub fn builtin_any(vm: &mut VM<'_>, args: ArgValues) -> RunResult<CallResult> {
    let iterable = args.get_one_arg("any", vm.heap)?;
    if vm.is_unfinished_generator(&iterable) {
        return vm.call_frozen_exact(FrozenFunction::AnyAll, [iterable, Value::Bool(false)]);
    }
    let iter = iterable.into_py_iter(vm)?.require_synchronous(vm)?;
    defer_drop!(iter, vm);
    let mut iter = iter.read(vm);

    while let Some(item) = iter.py_next(vm)? {
        defer_drop!(item, vm);
        if item.py_bool_sync(vm)? {
            return Ok(CallResult::Value(Value::Bool(true)));
        }
    }

    Ok(CallResult::Value(Value::Bool(false)))
}
