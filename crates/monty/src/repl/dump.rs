//! Idle REPL dumps store execution state with the session metadata. Suspended
//! dumps store it in `vm_state` alongside the suspended stack and frames.

use std::sync::Arc;

use ahash::AHashMap;
use monty_types::SourceRange;
use serde::{Deserialize, Serialize, Serializer, de::IgnoredAny, ser::SerializeStruct};

use super::{
    CompileOptions, Executor, Interns, MontyRepl, NameMap, OsPolicy, ReplResolveFutures, ReplSnapshot, Waiting,
};
use crate::{
    bytecode::{ExecutionState, LazyImports, ModuleCache, SnapshotDumpRef, SuspendedExecution},
    heap::{HeapId, TrackedHeap},
    modules::table::ModuleTable,
    types::SessionRandom,
    value::Value,
};

/// The idle session or the session metadata of a suspended snippet.
#[derive(Deserialize)]
#[serde(rename = "MontyRepl")]
pub(super) struct DumpedRepl<
    C = Arc<str>,
    R = SessionRandom,
    M = ModuleCache,
    L = LazyImports,
    O = Option<HeapId>,
    T = ModuleTable,
    G = Vec<Value>,
> {
    script_name: Arc<str>,
    next_input_id: u64,
    global_names: NameMap,
    interns: Interns,
    sources: AHashMap<String, Arc<str>>,
    options: CompileOptions,
    os_policy: Arc<OsPolicy>,
    #[serde(default)]
    legacy_binary_writes: bool,
    cwd: C,
    random: R,
    #[serde(default)]
    modules: M,
    #[serde(default)]
    lazy_imports: L,
    #[serde(default)]
    running_loop: O,
    #[serde(default)]
    sys_modules: T,
    #[serde(default)]
    future_annotations: bool,
    #[serde(deserialize_with = "crate::dump_upgrade::names::deserialize_heap")]
    heap: TrackedHeap,
    globals: G,
}

/// Older suspended dumps include placeholders here; do not decode them as owners.
type Placeholder = Option<IgnoredAny>;
pub(super) type DumpedReplMetadata =
    DumpedRepl<Placeholder, Placeholder, Placeholder, Placeholder, Placeholder, Placeholder, Placeholder>;

/// The owners of execution state that an idle dump holds beside the session metadata.
struct StateParts<C, R, M, L, O, T, G> {
    cwd: C,
    random: R,
    modules: M,
    lazy_imports: L,
    running_loop: O,
    sys_modules: T,
    globals: G,
}

impl<C, R, M, L, O, T, G> DumpedRepl<C, R, M, L, O, T, G> {
    fn into_repl(self, execution_state: impl FnOnce(StateParts<C, R, M, L, O, T, G>) -> ExecutionState) -> MontyRepl {
        MontyRepl {
            script_name: self.script_name,
            next_input_id: self.next_input_id,
            global_names: self.global_names,
            interns: self.interns,
            sources: self.sources,
            options: self.options,
            os_policy: self.os_policy,
            legacy_binary_writes: self.legacy_binary_writes,
            future_annotations: self.future_annotations,
            heap: self.heap,
            state: execution_state(StateParts {
                cwd: self.cwd,
                random: self.random,
                modules: self.modules,
                lazy_imports: self.lazy_imports,
                running_loop: self.running_loop,
                sys_modules: self.sys_modules,
                globals: self.globals,
            }),
        }
    }
}

impl From<DumpedRepl> for MontyRepl {
    fn from(dump: DumpedRepl) -> Self {
        dump.into_repl(|parts| ExecutionState {
            globals: parts.globals,
            cwd: parts.cwd,
            random: parts.random,
            modules: parts.modules,
            lazy_imports: parts.lazy_imports,
            sys_modules: parts.sys_modules,
            running_loop: parts.running_loop,
        })
    }
}

impl Serialize for MontyRepl {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ReplDumpRef {
            repl: self,
            state: Some(&self.state),
        }
        .serialize(serializer)
    }
}

/// Omits execution state when the accompanying `vm_state` already contains it.
struct ReplDumpRef<'a> {
    repl: &'a MontyRepl,
    state: Option<&'a ExecutionState>,
}

impl Serialize for ReplDumpRef<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let repl = self.repl;
        let fields = if self.state.is_some() { 17 } else { 10 };
        let mut map = serializer.serialize_struct("MontyRepl", fields)?;
        map.serialize_field("script_name", &repl.script_name)?;
        map.serialize_field("next_input_id", &repl.next_input_id)?;
        map.serialize_field("global_names", &repl.global_names)?;
        map.serialize_field("interns", &repl.interns)?;
        map.serialize_field("sources", &repl.sources)?;
        map.serialize_field("options", &repl.options)?;
        map.serialize_field("os_policy", &repl.os_policy)?;
        map.serialize_field("legacy_binary_writes", &repl.legacy_binary_writes)?;
        if let Some(state) = self.state {
            map.serialize_field("cwd", &state.cwd)?;
            map.serialize_field("random", &state.random)?;
            map.serialize_field("modules", &state.modules)?;
            map.serialize_field("lazy_imports", &state.lazy_imports)?;
            map.serialize_field("running_loop", &state.running_loop)?;
            map.serialize_field("sys_modules", &state.sys_modules)?;
        }
        map.serialize_field("future_annotations", &repl.future_annotations)?;
        map.serialize_field("heap", &repl.heap)?;
        if let Some(state) = self.state {
            map.serialize_field("globals", &state.globals)?;
        }
        map.end()
    }
}

/// A REPL suspended on one host call or name lookup.
#[derive(Deserialize, Serialize)]
#[serde(
    rename = "ReplSnapshot",
    bound(
        serialize = "R: Serialize, E: Serialize, V: Serialize, W: Serialize + AsRef<[Waiting]>",
        deserialize = "R: Deserialize<'de>, E: Deserialize<'de>, V: Deserialize<'de>, W: Deserialize<'de> + Default"
    )
)]
pub(super) struct DumpedReplSnapshot<R, E, V, W> {
    repl: R,
    executor: E,
    vm_state: V,
    /// Written only while a call the host made first runs, so other dumps keep their form.
    #[serde(default, skip_serializing_if = "no_waiting")]
    waiting: W,
}

/// Whether no call waits on a call the host made first.
fn no_waiting(waiting: &impl AsRef<[Waiting]>) -> bool {
    waiting.as_ref().is_empty()
}

impl ReplSnapshot {
    /// Borrows the fields shared by both suspended REPL dump forms.
    fn dump_ref(&self) -> DumpedReplSnapshot<ReplDumpRef<'_>, &Executor, SnapshotDumpRef<'_>, &Vec<Waiting>> {
        DumpedReplSnapshot {
            repl: ReplDumpRef {
                repl: &self.repl,
                state: None,
            },
            executor: &self.executor,
            vm_state: SnapshotDumpRef::new(&self.repl.state, &self.vm_state),
            waiting: &self.waiting,
        }
    }
}

impl Serialize for ReplSnapshot {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.dump_ref().serialize(serializer)
    }
}

pub(super) type LoadReplSnapshot = DumpedReplSnapshot<DumpedReplMetadata, Executor, SuspendedExecution, Vec<Waiting>>;

impl From<LoadReplSnapshot> for ReplSnapshot {
    fn from(dump: LoadReplSnapshot) -> Self {
        restore_snapshot(dump.repl, dump.executor, dump.vm_state, dump.waiting)
    }
}

/// Rejoins session metadata with execution state from the suspended VM record.
fn restore_snapshot(
    repl: DumpedReplMetadata,
    executor: Executor,
    vm_state: SuspendedExecution,
    waiting: Vec<Waiting>,
) -> ReplSnapshot {
    let SuspendedExecution { state, snapshot } = vm_state;
    ReplSnapshot {
        repl: repl.into_repl(|_| state),
        executor,
        vm_state: snapshot,
        waiting,
    }
}

/// A REPL suspended on unresolved futures.
#[derive(Deserialize, Serialize)]
#[serde(rename = "ReplResolveFutures")]
pub(super) struct DumpedReplFutures<R, E, V, C, P> {
    repl: R,
    executor: E,
    vm_state: V,
    pending_call_ids: C,
    position: P,
}

impl Serialize for ReplResolveFutures {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let DumpedReplSnapshot {
            repl,
            executor,
            vm_state,
            ..
        } = self.snapshot.dump_ref();
        DumpedReplFutures {
            repl,
            executor,
            vm_state,
            pending_call_ids: &self.pending_call_ids,
            position: &self.position,
        }
        .serialize(serializer)
    }
}

pub(super) type LoadReplFutures =
    DumpedReplFutures<DumpedReplMetadata, Executor, SuspendedExecution, Vec<u32>, SourceRange>;

impl From<LoadReplFutures> for ReplResolveFutures {
    fn from(dump: LoadReplFutures) -> Self {
        Self {
            snapshot: restore_snapshot(dump.repl, dump.executor, dump.vm_state, Vec::new()),
            pending_call_ids: dump.pending_call_ids,
            position: dump.position,
        }
    }
}
