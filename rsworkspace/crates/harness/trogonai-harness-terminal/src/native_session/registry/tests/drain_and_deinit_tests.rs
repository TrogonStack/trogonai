use std::sync::Arc;

use trogonai_harness_host::background_process::UnavailableProcesses;
use trogonai_harness_host::process_lineage::NoProcessLineage;

use super::*;
use crate::native_session::supported_registry::{deinit, deinit_recovery_attempt};
use crate::tmux_session::BackendSeams as TmuxBackendSeams;

struct RefusingProcessSpawn;

#[async_trait::async_trait]
impl trogonai_harness_host::process::ProcessSpawn for RefusingProcessSpawn {
    async fn run(
        &self,
        _command: trogonai_harness_host::process::Command,
    ) -> Result<trogonai_harness_host::process::ProcessOutput, trogonai_harness_host::process::ProcessError> {
        Err(trogonai_harness_host::process::ProcessError::SpawnFailed(String::from(
            "this fixture never spawns",
        )))
    }
}

/// The same all-memory seam bundle `session.rs`'s own tests build for
/// [`crate::tmux_session::BackendSeams`], reconstructed here rather
/// than shared: it is private to that module's own `mod tests`.
struct Seams {
    files: trogonai_harness_host::memory::MemoryFileSystem,
    private_files: trogonai_harness_host::private_file::MemoryPrivateFiles,
    processes: RefusingProcessSpawn,
    background_processes: UnavailableProcesses,
    roots: trogonai_harness_host::private_root::memory::MemoryPrivateRoots,
    listeners: trogonai_harness_host::private_listener::NoPrivateListeners,
    clock: trogonai_harness_host::memory::FixedClock,
    timer: trogonai_harness_host::memory::FixedTimer,
    environment: trogonai_harness_host::NoEnvironment,
    tracer: Arc<trogonai_harness_host::trace::Tracer>,
}

impl Seams {
    fn new() -> Self {
        let clock = trogonai_harness_host::memory::FixedClock::new();
        let timer = trogonai_harness_host::memory::FixedTimer::on(clock.clone());
        Self {
            files: trogonai_harness_host::memory::MemoryFileSystem::new(),
            private_files: trogonai_harness_host::private_file::MemoryPrivateFiles::new(),
            processes: RefusingProcessSpawn,
            background_processes: UnavailableProcesses,
            roots: trogonai_harness_host::private_root::memory::MemoryPrivateRoots::new(),
            listeners: trogonai_harness_host::private_listener::NoPrivateListeners,
            clock,
            timer,
            environment: trogonai_harness_host::NoEnvironment,
            tracer: Arc::new(trogonai_harness_host::trace::Tracer::new(Arc::new(
                trogonai_harness_host::memory::FixedClock::new(),
            ))),
        }
    }

    fn seams(&self) -> TmuxBackendSeams<'_> {
        TmuxBackendSeams {
            files: &self.files,
            private_files: &self.private_files,
            processes: &self.processes,
            background_processes: &self.background_processes,
            roots: &self.roots,
            listeners: &self.listeners,
            clock: &self.clock,
            timer: &self.timer,
            environment: &self.environment,
            tracer: &self.tracer,
        }
    }
}

#[test]
fn drain_empties_the_table_and_resets_references_and_recycle_cursor() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Running, true);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");
    registry.recycle_cursor = 5;

    let drained = registry.drain();

    assert_eq!(drained.len(), 1);
    assert!(Rc::ptr_eq(&drained[0], &session));
    assert!(registry.references.iter().all(|count| count.get() == 0));
    assert_eq!(registry.recycle_cursor, 0);
    assert!(
        futures_executor::block_on(registry.find(&session_id())).is_none(),
        "a drained table has nothing left to find"
    );
}

#[test]
fn drain_skips_empty_slots() {
    let mut registry = registry();

    let drained = registry.drain();

    assert!(drained.is_empty());
}

#[test]
fn deinit_drains_the_table_so_nothing_is_left_resident() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Closed, false);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");
    let seams = Seams::new();

    futures_executor::block_on(deinit(
        &mut registry,
        &NoProcessLineage,
        &UnavailableProcesses,
        &seams.seams(),
    ));

    assert!(
        futures_executor::block_on(registry.find(&session_id())).is_none(),
        "deinit leaves no session behind for a later find"
    );
}

#[test]
fn deinit_recovery_attempt_drains_the_table_so_nothing_is_left_resident() {
    let mut registry = registry();
    let session = handle("r-terminal", Lifecycle::Closed, false);
    futures_executor::block_on(registry.reserve(Rc::clone(&session))).expect("an empty table always has room");
    let seams = Seams::new();

    futures_executor::block_on(deinit_recovery_attempt(&mut registry, &seams.seams()));

    assert!(
        futures_executor::block_on(registry.find(&session_id())).is_none(),
        "deinitRecoveryAttempt leaves no session behind for a later find"
    );
}
