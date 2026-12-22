//! Implementation of the globals() builtin function.

use crate::{args::ArgValues, bytecode::VM, exception_private::RunResult, value::Value};

/// Implementation of the `globals()` builtin function.
///
/// Under an `exec()` / `eval()` globals dict this is that dict itself. Module
/// globals live in slots rather than a dict, so elsewhere it is a fresh snapshot
/// of the bound ones: writes to it never reach the module. See
/// `limitations/eval_exec.md`.
pub fn builtin_globals(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    args.check_zero_args("globals", vm.heap)?;
    vm.globals_dict()
}
