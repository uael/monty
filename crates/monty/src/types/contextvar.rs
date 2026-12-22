//! `contextvars.ContextVar` and the `Token` its `set()` hands back.
//!
//! Monty runs one implicit context, so a variable's current value lives on the variable itself
//! rather than in a `Context` mapping. `set()` records what the variable held in a
//! [`ContextVarToken`] and `reset()` puts it back, which is all a single context makes
//! observable; `limitations/contextvars.md` records what a real one would add.

use std::{fmt::Write, mem};

use crate::{
    args::{ArgValues, FromArgs},
    bytecode::{CallResult, VM},
    defer_drop,
    exception_private::{ExcType, ExcTypeExt, RunError, RunResult, SimpleException},
    hash::{HashValue, identity_hash},
    heap::{DropWithContext, HeapData, HeapId, HeapItem, HeapObjectRead, HeapReadOutput},
    py_attrs::PyAttrs,
    types::{LazyHeapSet, PyTrait, Type, TypeRef, py_trait::PyObjectIdentity, str::PyStr},
    value::Value,
};

/// A `contextvars.ContextVar`: its name, the default `get()` falls back to, and the value in
/// force.
///
/// Every field is an owned reference. `default` and `value` are `None` when the variable was
/// created without a default and while it is unset. The Python `None` cannot stand in for either:
/// `ContextVar('v', default=None).get()` returns `None` rather than raising.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ContextVar {
    name: Value,
    default: Option<Value>,
    value: Option<Value>,
}

/// The token `ContextVar.set()` returns and `ContextVar.reset()` spends.
///
/// `var` and `old_value` are owned references. A token restores exactly once; `used` is what
/// makes a second `reset()` raise, as in CPython.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct ContextVarToken {
    var: Value,
    old_value: Option<Value>,
    used: bool,
}

/// Argument shape for `ContextVar(name, /, *, default=...)`.
///
/// CPython parses it with `PyArg_ParseTupleAndKeywords` on `"O|$O:ContextVar"`, hence
/// `at_most_total` for the total count and `at_most_positional` for the overflow wording.
#[derive(FromArgs)]
#[from_args(name = "ContextVar", style = c_named, at_most_total, at_most_positional)]
struct ContextVarArgs {
    #[from_args(pos_only)]
    name: Value,
    #[from_args(kw_only, default)]
    default: Option<Value>,
}

impl ContextVar {
    /// Builds a `ContextVar` from a `contextvars.ContextVar(...)` call.
    pub(crate) fn init(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
        let ContextVarArgs { name, default } = ContextVarArgs::from_args(args, vm)?;
        if name.py_type(vm) != Type::Str {
            name.drop_with(vm);
            default.drop_with(vm);
            return Err(ExcType::type_error("context variable name must be a str"));
        }
        let var = Self {
            name,
            default,
            value: None,
        };
        Ok(Value::allocate(var, vm.heap))
    }

    /// The owned references, for the heap's GC child walker.
    pub(crate) fn owned_values(&self) -> impl Iterator<Item = &Value> {
        [Some(&self.name), self.default.as_ref(), self.value.as_ref()]
            .into_iter()
            .flatten()
    }
}

impl ContextVarToken {
    /// `Token()`: CPython refuses to make a token outside `ContextVar.set()`.
    pub(crate) fn init(vm: &mut VM<'_>, args: ArgValues) -> RunResult<Value> {
        args.drop_with(vm);
        Err(SimpleException::new_msg(ExcType::RuntimeError, "Tokens can only be created by ContextVars").into())
    }

    /// The owned references, for the heap's GC child walker.
    pub(crate) fn owned_values(&self) -> impl Iterator<Item = &Value> {
        [Some(&self.var), self.old_value.as_ref()].into_iter().flatten()
    }
}

impl HeapItem for ContextVar {
    fn py_dec_ref_ids(&mut self, stack: &mut Vec<HeapId>) {
        self.name.py_dec_ref_ids(stack);
        if let Some(default) = &mut self.default {
            default.py_dec_ref_ids(stack);
        }
        if let Some(value) = &mut self.value {
            value.py_dec_ref_ids(stack);
        }
    }
}

impl HeapItem for ContextVarToken {
    fn py_dec_ref_ids(&mut self, stack: &mut Vec<HeapId>) {
        self.var.py_dec_ref_ids(stack);
        if let Some(old_value) = &mut self.old_value {
            old_value.py_dec_ref_ids(stack);
        }
    }
}

impl<'h> PyTrait<'h> for HeapObjectRead<'h, ContextVar> {
    fn py_type(&self, _vm: &VM<'h>) -> TypeRef {
        Type::ContextVar.into()
    }

    fn py_eq_impl(&self, _other: &Value, _vm: &mut VM<'h>) -> RunResult<Option<bool>> {
        // CPython's `ContextVar` defines no `__eq__`, so two variables of the same name compare
        // unequal; identity is resolved before this is reached.
        Ok(None)
    }

    fn py_hash(&self, _vm: &mut VM<'h>) -> RunResult<Option<HashValue>> {
        Ok(Some(identity_hash(self.id())))
    }

    fn py_repr_fmt(&self, f: &mut impl Write, vm: &mut VM<'h>, heap_ids: &mut LazyHeapSet) -> RunResult<()> {
        // Cloned out first: recursing into `py_repr_fmt` needs the heap mutably.
        let (name, default) = {
            let this = self.get(vm.heap);
            (
                this.name.clone_with_heap(vm.heap),
                this.default.as_ref().map(|value| value.clone_with_heap(vm.heap)),
            )
        };
        defer_drop!(name, vm);
        defer_drop!(default, vm);
        f.write_str("<ContextVar name=")?;
        name.py_repr_fmt(f, vm, heap_ids)?;
        if let Some(default) = default {
            f.write_str(" default=")?;
            default.py_repr_fmt(f, vm, heap_ids)?;
        }
        Ok(write!(f, "{}>", vm.heap.at(self.py_identity().encoded()))?)
    }

    fn py_getattr(&self, attr: &PyStr<'h>, vm: &mut VM<'h>) -> RunResult<Option<CallResult>> {
        Ok(match attr.as_str(vm) {
            "name" => Some(CallResult::Value(self.get(vm.heap).name.clone_with_heap(vm.heap))),
            _ => None,
        })
    }
}

/// The methods of `ContextVar`, which its attribute table serves.
pub(crate) struct ContextVarMethods;

#[monty_macros::pyattrs]
impl<'heap> PyAttrs<'heap> for ContextVarMethods {
    type Receiver = HeapObjectRead<'heap, ContextVar>;

    /// `var.get()` / `var.get(default)`: the value in force, else the call's own default, else the
    /// variable's, else `LookupError`.
    #[pymethod(Get)]
    fn get<'h>(var: &HeapObjectRead<'h, ContextVar>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<Value> {
        let fallback = args.get_zero_one_arg("get", vm.heap)?;
        defer_drop!(fallback, vm);
        let this = var.get(vm.heap);
        let found = this
            .value
            .as_ref()
            .or(fallback.as_ref())
            .or(this.default.as_ref())
            .map(|value| value.clone_with_heap(vm.heap));
        match found {
            Some(value) => Ok(value),
            // CPython passes the variable itself as the exception's argument; see
            // `limitations/contextvars.md`.
            None => Err(SimpleException::new_msg(ExcType::LookupError, repr_of_id(var.id(), vm)?).into()),
        }
    }

    /// `var.set(value)`: binds `value` and hands back the token that undoes it.
    #[pymethod(Set)]
    fn set<'h>(var: &HeapObjectRead<'h, ContextVar>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<Value> {
        let value = args.get_one_arg("ContextVar.set", vm.heap)?;
        let old_value = var.get_mut(vm.heap).value.replace(value);
        let id = var.id();
        // The token holds the variable alive for as long as the reset it owns.
        vm.heap.inc_ref(id);
        let token = ContextVarToken {
            var: Value::Ref(id),
            old_value,
            used: false,
        };
        Ok(Value::allocate(token, vm.heap))
    }

    /// `var.reset(token)`: puts back what the `set()` that made `token` displaced.
    #[pymethod(Reset)]
    fn reset<'h>(var: &HeapObjectRead<'h, ContextVar>, args: ArgValues, vm: &mut VM<'h>) -> RunResult<Value> {
        let token = args.get_one_arg("ContextVar.reset", vm.heap)?;
        defer_drop!(token, vm);
        let owner = match token {
            Value::Ref(id) => match vm.heap.get(*id) {
                HeapData::ContextVarToken(held) => match held.var {
                    Value::Ref(var_id) => Some((*id, var_id)),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let Some((token_id, owner)) = owner else {
            let repr = repr_of(token, vm)?;
            return Err(ExcType::type_error(format!(
                "expected an instance of Token, got {repr}"
            )));
        };
        if owner != var.id() {
            let repr = repr_of(token, vm)?;
            return Err(SimpleException::new_msg(
                ExcType::ValueError,
                format!("{repr} was created by a different ContextVar"),
            )
            .into());
        }
        spend_token(token_id, vm)
    }
}

impl<'h> PyTrait<'h> for HeapObjectRead<'h, ContextVarToken> {
    fn py_type(&self, _vm: &VM<'h>) -> TypeRef {
        Type::ContextVarToken.into()
    }

    fn py_eq_impl(&self, _other: &Value, _vm: &mut VM<'h>) -> RunResult<Option<bool>> {
        Ok(None)
    }

    // CPython sets `Token.__hash__` to `None`, so a token is unhashable; the inherited default
    // says the same.

    fn py_repr_fmt(&self, f: &mut impl Write, vm: &mut VM<'h>, heap_ids: &mut LazyHeapSet) -> RunResult<()> {
        let (var, used) = {
            let this = self.get(vm.heap);
            (this.var.clone_with_heap(vm.heap), this.used)
        };
        defer_drop!(var, vm);
        f.write_str(if used { "<Token used var=" } else { "<Token var=" })?;
        var.py_repr_fmt(f, vm, heap_ids)?;
        Ok(write!(f, "{}>", vm.heap.at(self.py_identity().encoded()))?)
    }

    fn py_getattr(&self, attr: &PyStr<'h>, vm: &mut VM<'h>) -> RunResult<Option<CallResult>> {
        Ok(match attr.as_str(vm) {
            "var" => Some(CallResult::Value(self.get(vm.heap).var.clone_with_heap(vm.heap))),
            _ => None,
        })
    }

    fn py_is_context_manager(&self, _vm: &VM<'h>) -> bool {
        true
    }

    /// `with var.set(x) as token:`: CPython 3.14 made a token a context manager over the `set()`
    /// that made it.
    fn py_enter(&mut self, vm: &mut VM<'h>) -> RunResult<CallResult> {
        let id = self.id();
        vm.heap.inc_ref(id);
        Ok(CallResult::Value(Value::Ref(id)))
    }

    /// Leaving the block resets the variable, whether or not the body raised. A token already spent
    /// inside the block raises here, as in CPython.
    fn py_exit(&mut self, vm: &mut VM<'h>, _exc: Option<HeapId>) -> RunResult<CallResult> {
        spend_token(self.id(), vm).map(CallResult::Value)
    }
}

/// Spends a token: marks it used and puts back what its `set()` displaced.
///
/// Reached from `ContextVar.reset(token)`, which has already checked that the token belongs to the
/// variable, and from `Token.__exit__`, where it cannot belong to another.
fn spend_token(token_id: HeapId, vm: &mut VM<'_>) -> RunResult<Value> {
    let HeapReadOutput::ContextVarToken(token) = vm.heap.read(token_id) else {
        return Err(RunError::internal("a token id names a token"));
    };
    if token.get(vm.heap).used {
        let repr = repr_of_id(token_id, vm)?;
        return Err(
            SimpleException::new_msg(ExcType::RuntimeError, format!("{repr} has already been used once")).into(),
        );
    }
    token.get_mut(vm.heap).used = true;
    let held = token.get(vm.heap);
    let restored = held.old_value.as_ref().map(|value| value.clone_with_heap(vm.heap));
    let Value::Ref(var_id) = held.var else {
        restored.drop_with(vm);
        return Err(RunError::internal("a token holds its variable"));
    };
    let HeapReadOutput::ContextVar(var) = vm.heap.read(var_id) else {
        restored.drop_with(vm);
        return Err(RunError::internal("a token holds its variable"));
    };
    let replaced = mem::replace(&mut var.get_mut(vm.heap).value, restored);
    replaced.drop_with(vm);
    Ok(Value::None)
}

/// A value's repr as a plain string, for the messages that name one.
fn repr_of(value: &Value, vm: &mut VM<'_>) -> RunResult<String> {
    let mut repr = String::new();
    value.py_repr_fmt(&mut repr, vm, &mut LazyHeapSet::default())?;
    Ok(repr)
}

/// The `repr()` of a heap entry named by its id, for the messages that name a variable or a token
/// the caller holds no `Value` for. The reference is owned for the length of the call.
fn repr_of_id(id: HeapId, vm: &mut VM<'_>) -> RunResult<String> {
    vm.heap.inc_ref(id);
    let held = Value::Ref(id);
    defer_drop!(held, vm);
    repr_of(held, vm)
}
