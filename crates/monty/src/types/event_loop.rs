//! The event loop that `asyncio.get_running_loop()` gives while no program set a loop of its own.
//!
//! Sandbox code always runs inside the loop of Monty, so a program that asks whether a loop runs
//! gets yes. This object proves it, and schedules nothing: a program that needs a loop to make
//! tasks and futures sets one with `asyncio._set_running_loop`, which `get_running_loop` then gives.

use std::fmt::Write;

use crate::{
    args::ArgValues,
    bytecode::VM,
    exception_private::RunResult,
    hash::{HashValue, identity_hash},
    heap::{HeapId, HeapItem, HeapObjectRead},
    py_attrs::PyAttrs,
    types::{LazyHeapSet, PyTrait, Type, TypeRef, py_trait::PyObjectIdentity},
    value::Value,
};

/// The running loop of Monty, which holds nothing because it does nothing.
///
/// Each `get_running_loop()` call makes a new one, so two calls give two objects where CPython
/// gives one: no loop state exists for them to share.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct EventLoop;

impl HeapItem for EventLoop {
    fn py_dec_ref_ids(&mut self, _stack: &mut Vec<HeapId>) {}
}

#[monty_macros::pyattrs]
impl<'heap> PyAttrs<'heap> for EventLoop {
    type Receiver = HeapObjectRead<'heap, EventLoop>;

    #[pymethod(IsRunning)]
    fn is_running(_: &HeapObjectRead<'_, EventLoop>, args: ArgValues, vm: &mut VM<'_>) -> RunResult<Value> {
        args.check_zero_args("is_running", vm.heap)?;
        Ok(Value::Bool(true))
    }

    #[pymethod(IsClosed)]
    fn is_closed(_: &HeapObjectRead<'_, EventLoop>, args: ArgValues, vm: &mut VM<'_>) -> RunResult<Value> {
        args.check_zero_args("is_closed", vm.heap)?;
        Ok(Value::Bool(false))
    }
}

impl<'h> PyTrait<'h> for HeapObjectRead<'h, EventLoop> {
    fn py_type(&self, _vm: &VM<'h>) -> TypeRef {
        Type::EventLoop.into()
    }

    fn py_eq_impl(&self, _other: &Value, _vm: &mut VM<'h>) -> RunResult<Option<bool>> {
        Ok(None)
    }

    fn py_hash(&self, _vm: &mut VM<'h>) -> RunResult<Option<HashValue>> {
        Ok(Some(identity_hash(self.id())))
    }

    fn py_repr_fmt(&self, f: &mut impl Write, vm: &mut VM<'h>, _heap_ids: &mut LazyHeapSet) -> RunResult<()> {
        Ok(write!(
            f,
            "<EventLoop running=True{}>",
            vm.heap.at(self.py_identity().encoded())
        )?)
    }
}
