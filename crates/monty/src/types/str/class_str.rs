//! Instances of classes that inherit `str`.
//!
//! Such an instance is a [`HeapStr`] that holds its class: it *is* a string, so every string operation reads it
//! without knowing, and the class only adds members and type identity. See `limitations/classes.md`.

use super::{HeapStr, PyStr};
use crate::{
    args::ArgValues,
    bytecode::{CallResult, VM},
    defer_drop,
    exception_private::{ExcType, ExcTypeExt, RunResult},
    heap::{Heap, HeapData, HeapId},
    types::{
        Dict, Type, TypeRef, descriptor,
        instance::{class_lookup, is_method_value},
    },
    value::Value,
};

/// The dunders `str` answers from the characters themselves, which a class that inherits `str` may therefore
/// not define: Monty runs the string's own protocol and would never reach a class member of the same name.
const STR_OWN_DUNDERS: &[&str] = &[
    "__new__",
    "__repr__",
    "__str__",
    "__format__",
    "__bool__",
    "__len__",
    "__hash__",
    "__eq__",
    "__ne__",
    "__lt__",
    "__le__",
    "__gt__",
    "__ge__",
    "__iter__",
    "__contains__",
    "__getitem__",
    "__add__",
    "__mul__",
    "__rmul__",
    "__mod__",
    "__rmod__",
];

/// Allocates a string that is an instance of `class_id`, a class that inherits `str`.
///
/// Never interned or inline, however short: only a heap string carries a class. The string takes a new reference
/// on the class.
pub(crate) fn allocate_class_string(text: impl Into<Box<str>>, class_id: HeapId, heap: &Heap) -> Value {
    heap.inc_ref(class_id);
    Value::allocate(HeapStr::with_class(text.into(), class_id), heap)
}

/// The class a heap string is an instance of, or `None` for a plain string or any other object.
#[inline]
pub(crate) fn string_class(id: HeapId, heap: &Heap) -> Option<HeapId> {
    match heap.get(id) {
        HeapData::Str(text) => text.class(),
        _ => None,
    }
}

/// Whether the class `class_id` inherits `str`, so its instances are strings.
pub(crate) fn class_inherits_str(class_id: HeapId, heap: &Heap) -> bool {
    match heap.get(class_id) {
        HeapData::Class(class) => class.ancestors().contains(&TypeRef::Native(Type::Str)),
        _ => false,
    }
}

/// Refuses a namespace that a class inheriting `str` could not honour: an `__init__`, which would have no
/// attributes to write, or a dunder the string answers itself.
pub(crate) fn check_str_class_namespace(class_name: &str, namespace: &Dict, vm: &VM<'_>) -> RunResult<()> {
    if namespace.get_by_str("__init__", vm.heap, vm.interns).is_some() {
        return Err(ExcType::type_error(format!(
            "class '{class_name}' inherits str and defines __init__; an instance of it is a string, \
             which holds no attributes of its own"
        )));
    }
    match STR_OWN_DUNDERS
        .iter()
        .find(|dunder| namespace.get_by_str(dunder, vm.heap, vm.interns).is_some())
    {
        Some(dunder) => Err(ExcType::type_error(format!(
            "class '{class_name}' inherits str and defines {dunder}, which the string answers itself"
        ))),
        None => Ok(()),
    }
}

/// Constructs an instance of `class_id`, a class that inherits `str`, from the arguments `str(...)` takes.
pub(crate) fn instantiate_str_class(class_id: HeapId, args: ArgValues, vm: &mut VM<'_>) -> RunResult<CallResult> {
    let text = PyStr::init(vm, args)?;
    defer_drop!(text, vm);
    let text = text.as_str(vm).expect("str() answers a string").to_owned();
    Ok(CallResult::Value(allocate_class_string(text, class_id, vm.heap)))
}

/// Reads `attr` from the class of the string `id`: a member of the class wins over the `str` member of the
/// same name, as CPython looks the type up first. `None` leaves the read to `str`.
pub(crate) fn class_string_getattr<'h>(
    id: HeapId,
    class_id: HeapId,
    attr: &PyStr<'h>,
    vm: &mut VM<'h>,
) -> RunResult<Option<CallResult>> {
    let attr = attr.as_str(vm);
    match class_lookup(class_id, attr, vm.heap, vm.interns) {
        Some(member) => {
            let member = member.clone_with_heap(vm.heap);
            defer_drop!(member, vm);
            descriptor::get(member, Some(id), class_id, vm).map(Some)
        }
        None if attr == "__class__" => {
            vm.heap.inc_ref(class_id);
            Ok(Some(CallResult::Value(Value::Ref(class_id))))
        }
        None => Ok(None),
    }
}

/// Calls the member `attr` of the class of the string `id` with `args`, or gives `args` back when the class
/// defines no such member, for the `str` method of that name.
pub(crate) fn call_class_string_attr(
    id: HeapId,
    class_id: HeapId,
    attr: &str,
    args: ArgValues,
    vm: &mut VM<'_>,
) -> Result<RunResult<CallResult>, ArgValues> {
    let Some(member) = class_lookup(class_id, attr, vm.heap, vm.interns) else {
        return Err(args);
    };
    let member = member.clone_with_heap(vm.heap);
    defer_drop!(member, vm);
    Ok(if is_method_value(member, vm) {
        vm.heap.inc_ref(id);
        vm.call_function(member, args.prepend(Value::Ref(id)))
    } else {
        descriptor::bind_and_call(member, Some(id), class_id, args, vm)
    })
}
