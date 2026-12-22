//! Implementation of the `contextvars` module.
//!
//! The module exports the two type objects and nothing else: Monty runs one
//! implicit context, so `Context` and `copy_context()` would have nothing to
//! copy. See `limitations/contextvars.md` and [`crate::types::contextvar`].

use crate::{
    bytecode::VM,
    intern::StaticStrings,
    types::{Module, Type},
    value::Value,
};

/// Creates the `contextvars` module.
pub fn create_module(vm: &mut VM<'_>) -> Module {
    let mut module = Module::new(StaticStrings::Contextvars, vm.interns);
    module.set_attr(StaticStrings::ContextVar, Value::from(Type::ContextVar), vm);
    module.set_attr(StaticStrings::Token, Value::from(Type::ContextVarToken), vm);
    module
}
