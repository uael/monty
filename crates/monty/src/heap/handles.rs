//! Handles: the values of the sandbox with no data form, and its classes, that
//! a session holds for its host.
//!
//! A function, a generator or a template carries no data the host could hand
//! back as itself: it crosses as a handle, and the session holds the value
//! under that handle until the host releases it, so a value the sandbox let go
//! of is still there when the host hands it back or calls it. A class crosses
//! as its type node under its boundary uuid, held the same way. Only a session
//! that asked for handles holds them; every other session sends such a value's
//! `repr()`.

use std::{collections::BTreeMap, mem};

use ahash::AHashMap;
use monty_types::MontyUuid;

use super::{Heap, HeapId, HeapReader};
use crate::{
    boundary_uuid::create_uuid, builtins::Builtins, intern::FunctionId, modules::ModuleFunctions,
    py_attrs::NativeMethod, value::Value,
};

/// One value a session holds under a handle. A heap value is held by one
/// reference; the others are immediate values and need none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) enum Held {
    Ref(HeapId),
    Def(FunctionId),
    Module(ModuleFunctions),
    Builtin(Builtins),
    Method(NativeMethod),
}

impl Held {
    /// The held form of a value that can be held, by its identity.
    pub(crate) fn of(value: &Value) -> Option<Self> {
        match value {
            Value::Ref(id) => Some(Self::Ref(*id)),
            Value::DefFunction(function) => Some(Self::Def(*function)),
            Value::ModuleFunction(function) => Some(Self::Module(*function)),
            Value::Builtin(builtin) => Some(Self::Builtin(*builtin)),
            Value::NativeMethod(method) => Some(Self::Method(*method)),
            _ => None,
        }
    }
}

/// What a session holds for its host, by handle and by value. A dump keeps
/// the handles; the index by value is rebuilt from them.
#[derive(Debug, Default)]
pub(crate) struct Handles {
    by_id: BTreeMap<MontyUuid, Held>,
    by_value: AHashMap<Held, MontyUuid>,
}

impl serde::Serialize for Handles {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.by_id.serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for Handles {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let by_id = BTreeMap::<MontyUuid, Held>::deserialize(deserializer)?;
        let by_value = by_id.iter().map(|(id, held)| (*held, *id)).collect();
        Ok(Self { by_id, by_value })
    }
}

impl Heap {
    /// Whether the session holds handles.
    pub(crate) fn holds_handles(&self) -> bool {
        self.handles.is_some()
    }

    /// The value held under `id`, as a new reference, if it is held.
    pub(crate) fn held(&self, id: &MontyUuid) -> Option<Value> {
        let held = *self.handles.as_ref()?.by_id.get(id)?;
        Some(match held {
            Held::Ref(heap_id) => {
                self.inc_ref(heap_id);
                Value::Ref(heap_id)
            }
            Held::Def(function) => Value::DefFunction(function),
            Held::Module(function) => Value::ModuleFunction(function),
            Held::Builtin(builtin) => Value::Builtin(builtin),
            Held::Method(method) => Value::NativeMethod(method),
        })
    }
}

impl HeapReader<'_> {
    /// From now on, every value with no data form and every class that crosses
    /// to the host is held under a handle until the host releases it.
    pub(crate) fn hold_handles(&mut self) {
        self.heap.handles.get_or_insert_default();
    }

    /// The handle `held` crosses under, held from now on, or `None` when the
    /// session holds no handles. A value held already keeps its handle; a new
    /// one takes `id` when it has a boundary uuid of its own, and a fresh one otherwise.
    pub(crate) fn hold(&mut self, held: Held, id: Option<MontyUuid>) -> Option<MontyUuid> {
        let handles = self.heap.handles.as_mut()?;
        if let Some(existing) = handles.by_value.get(&held) {
            return Some(*existing);
        }
        let id = id.unwrap_or_else(create_uuid);
        handles.by_id.insert(id, held);
        handles.by_value.insert(held, id);
        if let Held::Ref(heap_id) = held {
            self.heap.inc_ref(heap_id);
        }
        Some(id)
    }

    /// The host holds `id` no more: the session lets go of the value, which
    /// lives on only if something else holds it. Whether it was held.
    pub(crate) fn release(&mut self, id: &MontyUuid) -> bool {
        let Some(handles) = self.heap.handles.as_mut() else {
            return false;
        };
        let Some(held) = handles.by_id.remove(id) else {
            return false;
        };
        handles.by_value.remove(&held);
        if let Held::Ref(heap_id) = held {
            self.dec_ref(heap_id);
        }
        true
    }

    /// Lets go of every held value, as a session does when it ends.
    pub(crate) fn release_all(&mut self) {
        let Some(handles) = self.heap.handles.as_mut() else {
            return;
        };
        handles.by_value.clear();
        for held in mem::take(&mut handles.by_id).into_values() {
            if let Held::Ref(heap_id) = held {
                self.dec_ref(heap_id);
            }
        }
    }
}
