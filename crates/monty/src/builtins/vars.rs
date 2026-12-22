//! The `vars()` builtin.

use crate::{
    args::ArgValues,
    bytecode::VM,
    defer_drop,
    exception_private::{ExcType, ExcTypeExt, RunResult},
    heap::HeapData,
    types::Dict,
    value::Value,
};

/// `vars(object=...)`: the namespace of a module, a class or an instance, or `locals()` with no argument.
///
/// The result is a new dict rather than the namespace itself, so a write to it never reaches the object, as with
/// `globals()` and `locals()`; see `limitations/builtins.md`.
pub(crate) fn builtin_vars(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    let Some(object) = args.get_zero_one_arg("vars", vm.heap)? else {
        return vm.locals_dict();
    };
    defer_drop!(object, vm);
    let namespace = match object {
        Value::Ref(id) => match vm.heap.get(*id) {
            HeapData::Module(module) => Some(module.attrs()),
            HeapData::Class(class) => Some(class.namespace()),
            HeapData::Instance(instance) => Some(instance.attrs()),
            // An instance of a class that inherits `str` holds no attributes of its own.
            HeapData::Str(text) if text.class().is_some() => None,
            _ => return Err(ExcType::type_error("vars() argument must have __dict__ attribute")),
        },
        _ => return Err(ExcType::type_error("vars() argument must have __dict__ attribute")),
    };
    let pairs = namespace.map_or_else(Vec::new, |namespace| {
        namespace
            .iter()
            .map(|(key, value)| (key.clone_with_heap(vm.heap), value.clone_with_heap(vm.heap)))
            .collect()
    });
    Ok(Value::allocate(Dict::from_pairs(pairs, vm)?, vm.heap))
}
