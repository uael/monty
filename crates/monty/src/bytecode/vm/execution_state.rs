use std::{mem, sync::Arc};

use super::{ModuleCache, lazy_import::LazyImports};
use crate::{
    heap::{ContainsHeap, DropWithContext, HeapId},
    modules::table::ModuleTable,
    types::SessionRandom,
    value::Value,
};

/// State shared by all VM turns of a run or REPL session.
#[derive(Debug)]
pub(crate) struct ExecutionState {
    /// Global values indexed by the session's name slots.
    pub(crate) globals: Vec<Value>,
    /// Virtual working directory, including changes made by `os.chdir`.
    pub(crate) cwd: Arc<str>,
    /// The module generator and state for initializing unseeded generators.
    pub(crate) random: SessionRandom,
    /// Imported file modules, including any whose body is still executing.
    pub(crate) modules: ModuleCache,
    pub(crate) lazy_imports: LazyImports,
    /// The `sys.modules` dict, which an import reads before [`ModuleCache`] and writes after a load.
    pub(crate) sys_modules: ModuleTable,
    /// The loop that `asyncio._set_running_loop` set, OWNED, which `get_running_loop`,
    /// `create_task` and `gather` ask, as CPython's loop of the thread. Monty runs one thread.
    pub(crate) running_loop: Option<HeapId>,
}

impl ExecutionState {
    /// Initializes a run or session before its first turn.
    pub(crate) fn new(globals: Vec<Value>, cwd: Arc<str>) -> Self {
        Self {
            globals,
            cwd,
            random: SessionRandom::default(),
            modules: ModuleCache::default(),
            lazy_imports: LazyImports::default(),
            sys_modules: ModuleTable::default(),
            running_loop: None,
        }
    }

    /// Releases the session's owned heap references before its heap is dropped.
    pub(crate) fn clear_heap_values(&mut self, heap: &mut impl ContainsHeap) {
        mem::take(&mut self.globals).drop_with(heap);
        mem::take(&mut self.modules).drop_with(heap);
        mem::take(&mut self.sys_modules).drop_with(heap);
        if let Some(running) = self.running_loop.take() {
            heap.dec_ref(running);
        }
    }
}

impl<C: ContainsHeap> DropWithContext<C> for ExecutionState {
    fn drop_with(mut self, ctx: &mut C) {
        self.clear_heap_values(ctx);
    }
}
