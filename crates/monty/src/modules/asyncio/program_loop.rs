//! A loop that a program sets as the running loop, as CPython's `asyncio._set_running_loop` lets
//! a loop written in Python do.
//!
//! While one is set, `get_running_loop` gives it, `create_task` gives what its `create_task`
//! makes, and `gather` asks it for a task of each coroutine and for the future that it gives. The
//! loop is an object of the program: each of these calls is a method call on it, and each runs to
//! its end before the next, since a loop of Python answers at once.

use std::mem;

use crate::{
    args::{ArgValues, KwargsValues},
    bytecode::VM,
    defer_drop,
    exception_private::{ExcType, ExcTypeExt, RunError, RunResult},
    heap::{DropWithContext, HeapData, HeapId},
    intern::StaticStrings,
    modules::{ModuleFunctions, asyncio::AsyncioFunctions},
    types::{EventLoop, List, Partial, PyTrait, instance::class_defines},
    value::Value,
};

/// The loop that the program set, with a reference of its own.
pub(super) fn running(vm: &mut VM<'_>) -> Option<Value> {
    let id = (*vm.running_loop)?;
    vm.heap.inc_ref(id);
    Some(Value::Ref(id))
}

/// `asyncio._set_running_loop(loop)`: the loop that `get_running_loop`, `create_task` and
/// `gather` ask from here on, or none for `None`.
pub(super) fn set(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    let running = args.get_one_arg("_set_running_loop", vm.heap)?;
    let id = match running {
        Value::None => None,
        Value::Ref(id) => Some(id),
        other => {
            let name = other.py_type_name(vm).into_owned();
            other.drop_with(vm);
            return Err(ExcType::type_error(format!(
                "a running loop is an object, not '{name}'"
            )));
        }
    };
    if let Some(old) = mem::replace(vm.running_loop, id) {
        vm.heap.dec_ref(old);
    }
    Ok(Value::None)
}

/// `asyncio.get_running_loop()`: the loop that the program set, or else proof that the loop of
/// Monty runs, which it always does while sandbox code runs.
pub(super) fn get_running_loop(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    args.check_zero_args("get_running_loop", vm.heap)?;
    Ok(match running(vm) {
        Some(running) => running,
        None => Value::allocate(EventLoop, vm.heap),
    })
}

/// `asyncio.create_task(coro)` while a program set a loop: what the loop's own `create_task`
/// makes, as in CPython.
pub(super) fn create_task(running: Value, args: ArgValues, vm: &mut VM<'_>) -> RunResult<Value> {
    defer_drop!(running, vm);
    method(running, StaticStrings::CreateTask, args, vm)
}

/// What the method `name` of an object of the program gives, called at once.
fn method(target: &Value, name: StaticStrings, args: ArgValues, vm: &mut VM<'_>) -> RunResult<Value> {
    let target = target.clone_with_heap(vm.heap);
    let name = vm.interns.intern_static(name);
    vm.call_attr(target, name, args)?.require_synchronous(vm)
}

/// The class of an instance of the program, or `None` for any other value.
fn class_of(value: &Value, vm: &VM<'_>) -> Option<HeapId> {
    match value {
        Value::Ref(id) => match vm.heap.get(*id) {
            HeapData::Instance(instance) => Some(instance.class()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether `value` is a future, as CPython's `isfuture` tells one: its class binds
/// `_asyncio_future_blocking`.
fn is_future(value: &Value, vm: &VM<'_>) -> bool {
    class_of(value, vm).is_some_and(|class| class_defines(class, "_asyncio_future_blocking", vm))
}

/// Whether `gather` asks the loop for a task of `value`: a coroutine, or an object with
/// `__await__`, which the loop takes as it is where CPython wraps it in a coroutine first.
fn is_awaitable(value: &Value, vm: &VM<'_>) -> bool {
    matches!(value, Value::Ref(id) if vm.heap.get(*id).is_coroutine())
        || class_of(value, vm).is_some_and(|class| class_defines(class, "__await__", vm))
}

/// `gather(*awaitables)` on a loop of the program, as CPython's: each coroutine becomes a task of
/// the loop, and each future stays itself. The future that `gather` gives is the loop's own, and
/// is done with the list of the results in order once each child is, or with the first exception,
/// or the cancel of a child, that comes.
pub(super) fn gather(running: Value, awaitables: Vec<Value>, vm: &mut VM<'_>) -> RunResult<Value> {
    defer_drop!(running, vm);
    let children = children(running, awaitables, vm)?;
    let outer = match method(running, StaticStrings::CreateFuture, ArgValues::Empty, vm) {
        Ok(outer) => outer,
        Err(error) => {
            children.drop_with(vm);
            return Err(error);
        }
    };
    if children.is_empty() {
        let empty = List::allocate(Vec::new(), vm.heap);
        method(&outer, StaticStrings::SetResult, ArgValues::One(empty), vm)?.drop_with(vm);
        return Ok(outer);
    }
    let held: Vec<Value> = children.iter().map(|child| child.clone_with_heap(vm.heap)).collect();
    let bound = ArgValues::ArgsKargs {
        args: vec![
            Value::ModuleFunction(ModuleFunctions::Asyncio(AsyncioFunctions::GatherDone)),
            outer.clone_with_heap(vm.heap),
            List::allocate(held, vm.heap),
        ],
        kwargs: KwargsValues::Empty,
    };
    let callback = Partial::init(vm, bound)?;
    defer_drop!(callback, vm);
    let mut added = Ok(());
    for child in children {
        if added.is_ok() {
            let given = ArgValues::One(callback.clone_with_heap(vm.heap));
            added = method(&child, StaticStrings::AddDoneCallback, given, vm).map(|done| done.drop_with(vm));
        }
        child.drop_with(vm);
    }
    added.map(|()| outer)
}

/// The child of each awaitable of a `gather` on a loop of the program.
fn children(running: &Value, awaitables: Vec<Value>, vm: &mut VM<'_>) -> RunResult<Vec<Value>> {
    let mut children = Vec::with_capacity(awaitables.len());
    let mut rest = awaitables.into_iter();
    let mut made = Ok(());
    for awaitable in rest.by_ref() {
        let child = if is_future(&awaitable, vm) {
            Ok(awaitable)
        } else if is_awaitable(&awaitable, vm) {
            method(running, StaticStrings::CreateTask, ArgValues::One(awaitable), vm)
        } else {
            awaitable.drop_with(vm);
            Err(ExcType::type_error(
                "An asyncio.Future, a coroutine or an awaitable is required",
            ))
        };
        match child {
            Ok(child) => children.push(child),
            Err(error) => {
                made = Err(error);
                break;
            }
        }
    }
    for left in rest {
        left.drop_with(vm);
    }
    match made {
        Ok(()) => Ok(children),
        Err(error) => {
            children.drop_with(vm);
            Err(error)
        }
    }
}

/// The callback of a child of a `gather` on a loop of the program, as CPython's: the first
/// exception or cancel of a child ends the outer future with it, and once each child is done the
/// outer future is done with their results.
pub(super) fn gather_done(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
    let mut given = args.into_pos_only("_gather_done", vm.heap)?;
    let (Some(outer), Some(held), Some(child)) = (given.next(), given.next(), given.next()) else {
        given.drop_with(vm);
        return Err(ExcType::type_error(
            "_gather_done takes the outer future, the children and a child",
        ));
    };
    given.drop_with(vm);
    defer_drop!(outer, vm);
    defer_drop!(held, vm);
    defer_drop!(child, vm);
    if truth(outer, StaticStrings::Done, vm)? {
        // CPython reads the exception of a child that ended after the outer future, so it never
        // says that nothing read it.
        if !truth(child, StaticStrings::Cancelled, vm)? {
            method(child, StaticStrings::Exception, ArgValues::Empty, vm)?.drop_with(vm);
        }
        return Ok(Value::None);
    }
    if let Some(failed) = failure(child, vm)? {
        method(outer, StaticStrings::SetException, ArgValues::One(failed), vm)?.drop_with(vm);
        return Ok(Value::None);
    }
    let children = held_children(held, vm)?;
    defer_drop!(children, vm);
    // The outer future waits for each child, and a child that failed ends it through its own
    // callback, as each failing child does in CPython.
    for one in children {
        if !truth(one, StaticStrings::Done, vm)? || failure(one, vm)?.map(|failed| failed.drop_with(vm)).is_some() {
            return Ok(Value::None);
        }
    }
    let mut results = Vec::with_capacity(children.len());
    for one in children {
        match method(one, StaticStrings::Result, ArgValues::Empty, vm) {
            Ok(result) => results.push(result),
            Err(error) => {
                results.drop_with(vm);
                return Err(error);
            }
        }
    }
    let results = List::allocate(results, vm.heap);
    method(outer, StaticStrings::SetResult, ArgValues::One(results), vm)?.drop_with(vm);
    Ok(Value::None)
}

/// The truth of what the method `name` of `target` gives.
fn truth(target: &Value, name: StaticStrings, vm: &mut VM<'_>) -> RunResult<bool> {
    let value = method(target, name, ArgValues::Empty, vm)?;
    defer_drop!(value, vm);
    value.py_bool_sync(vm)
}

/// What ended a child that is done with no result: the error of its cancel, or its exception.
fn failure(child: &Value, vm: &mut VM<'_>) -> RunResult<Option<Value>> {
    if truth(child, StaticStrings::Cancelled, vm)? {
        return method(child, StaticStrings::MakeCancelledError, ArgValues::Empty, vm).map(Some);
    }
    let raised = method(child, StaticStrings::Exception, ArgValues::Empty, vm)?;
    Ok(if matches!(raised, Value::None) {
        None
    } else {
        Some(raised)
    })
}

/// The children that a `gather` holds in its list, each with a reference of its own.
fn held_children(held: &Value, vm: &mut VM<'_>) -> RunResult<Vec<Value>> {
    let Value::Ref(id) = held else {
        return Err(RunError::internal("gather children are a list"));
    };
    let HeapData::List(list) = vm.heap.get(*id) else {
        return Err(RunError::internal("gather children are a list"));
    };
    list.items().to_vec(vm.heap)
}
