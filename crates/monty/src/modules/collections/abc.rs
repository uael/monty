//! The `collections.abc` module.
//!
//! Each name is the [`Marker`] `typing` exports under the same name, so `Callable`, `Mapping` and the rest mean
//! one value whichever module a program takes them from. `isinstance` answers each from what the value is; see
//! `limitations/collections.md`.

use crate::{
    bytecode::VM,
    intern::StaticStrings,
    types::Module,
    value::{Marker, Value},
};

/// The abstract base classes the module exports, a subset of CPython's.
pub(crate) const ABC_ATTRS: &[StaticStrings] = &[
    StaticStrings::Callable,
    StaticStrings::CoroutineType,
    StaticStrings::Generator,
    StaticStrings::Iterable,
    StaticStrings::IteratorType,
    StaticStrings::Mapping,
    StaticStrings::Sequence,
];

/// Creates the `collections.abc` module.
pub fn create_module(vm: &mut VM<'_>) -> Module {
    let mut module = Module::new(StaticStrings::CollectionsAbc, vm.interns);
    for name in ABC_ATTRS {
        module.set_attr(*name, Value::Marker(Marker(*name)), vm);
    }
    module
}
