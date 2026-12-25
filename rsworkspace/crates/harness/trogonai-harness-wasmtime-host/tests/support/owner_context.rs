use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;
use trogonai_harness_agent::project_context::DefaultContextProvider;
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, MemorySecretStore, OfflineTransport};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{
    Capabilities, FileReadLimit, FileSystem, FsError, Host, MapEnvironment, Metadata, NoUrlOpener,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_types::FileIdentity;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::workspace::{CommandPermission, WorkspaceInfo};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai_context::workspace_context::{
    self as wit, HostInstructionSelection, HostInstructionTurn, HostInstructionTurnWithStore, HostWithStore,
};
use trogonai_harness_wasmtime_host::{HostState, engine};
use wasmtime::component::{HasSelf, Resource};

type H = HasSelf<HostState>;
const WAIT: Duration = crate::support::HANG_GUARD;

struct Files {
    inner: MemoryFileSystem,
    armed: AtomicBool,
    entered: Notify,
    resume: Notify,
    paused: AtomicUsize,
    finished: AtomicUsize,
    cancelled: AtomicUsize,
}

impl Files {
    fn new() -> Self {
        Self {
            inner: MemoryFileSystem::new()
                .with_directory("/workspace")
                .with_directory("/workspace/src")
                .with_file("/workspace/AGENTS.md", "Keep workspace rules.")
                .with_file("/workspace/src/AGENTS.md", "Keep scoped rules."),
            armed: AtomicBool::new(false),
            entered: Notify::new(),
            resume: Notify::new(),
            paused: AtomicUsize::new(0),
            finished: AtomicUsize::new(0),
            cancelled: AtomicUsize::new(0),
        }
    }
}

struct PausedRead<'a> {
    files: &'a Files,
    resumed: bool,
}

impl Drop for PausedRead<'_> {
    fn drop(&mut self) {
        self.files.paused.fetch_sub(1, Ordering::SeqCst);
        if self.resumed {
            self.files.finished.fetch_add(1, Ordering::SeqCst);
        } else {
            self.files.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl FileSystem for Files {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.inner.read(path).await
    }
    async fn read_prefix_bounded(&self, path: &Path, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.inner.read_prefix_bounded(path, limit).await
    }
    async fn read_range(&self, path: &Path, offset: u64, length: usize) -> Result<Vec<u8>, FsError> {
        if self.armed.swap(false, Ordering::SeqCst) {
            self.paused.fetch_add(1, Ordering::SeqCst);
            let mut read = PausedRead {
                files: self,
                resumed: false,
            };
            self.entered.notify_one();
            self.resume.notified().await;
            read.resumed = true;
        }
        self.inner.read_range(path, offset, length).await
    }
    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        self.inner.write(path, bytes).await
    }
    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(path).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(path).await
    }
    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove(path).await
    }
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove_dir(path).await
    }
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.inner.create_dir_all(path).await
    }
    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.inner.rename(from, to).await
    }
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.inner.canonicalize(path).await
    }
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.inner.read_link(path).await
    }
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.inner.entry_identity(path).await
    }
}

fn fixture() -> anyhow::Result<(wasmtime::Store<HostState>, Arc<Files>)> {
    let files = Arc::new(Files::new());
    let host = Arc::new(
        Host::builder(
            Capabilities::SANDBOXED,
            Arc::new(FixedClock::new()),
            files.clone(),
            Arc::new(OfflineTransport),
            Arc::new(MemorySecretStore::new()),
            Arc::new(NoUrlOpener),
        )
        .build(),
    );
    let environment = Arc::new(MapEnvironment::default());
    let provider = Arc::new(DefaultContextProvider::new(
        host.clone(),
        environment.clone(),
        Arc::new(Tracer::disabled()),
        TargetOs::Other,
        None,
    ));
    let state = HostState::in_memory().with_context_service(
        provider,
        PathBuf::from("/workspace"),
        WorkspaceInfo {
            root: "/workspace".into(),
            cwd: "/workspace".into(),
            home: String::new(),
            git_available: false,
            ephemeral: true,
            permission: CommandPermission::Prompt,
        },
        host,
        environment,
    );
    Ok((wasmtime::Store::new(&engine()?, state), files))
}

fn initial() -> wit::InitialInstructionRequest {
    wit::InitialInstructionRequest {
        targets: Vec::new(),
        upstream_omissions: Vec::new(),
        upstream_omission_overflow: None,
    }
}

fn later() -> wit::LaterInstructionRequest {
    wit::LaterInstructionRequest {
        targets: vec![wit::InstructionTarget {
            path: wit::RelativePath {
                value: "src/file.rs".into(),
            },
            kind: wit::TargetKind::File,
        }],
        prior_source_stamps: Vec::new(),
    }
}

#[tokio::test]
async fn dropping_a_turn_during_gather_refuses_an_orphan_selection() -> anyhow::Result<()> {
    let (mut store, files) = fixture()?;
    for _ in 0..24 {
        tokio::time::timeout(
            WAIT,
            store.run_concurrent(async |accessor| {
                let turn = H::open_instructions(accessor).await.unwrap();
                files.armed.store(true, Ordering::SeqCst);
                let gather = H::gather_initial(accessor, Resource::new_borrow(turn.rep()), initial());
                tokio::pin!(gather);
                tokio::select! {
                    value = &mut gather => panic!("gather must be held in the host filesystem: {value:?}"),
                    () = files.entered.notified() => {}
                }
                accessor
                    .with(|mut access| HostInstructionTurn::drop(access.get(), turn))
                    .unwrap();
                files.resume.notify_one();
                assert!(
                    matches!(gather.await, Err(wit::ContextError::Conflict)),
                    "a gather finishing after its owner drops must not publish an orphan selection"
                );
            }),
        )
        .await??;
    }
    assert_eq!(files.paused.load(Ordering::SeqCst), 0);
    assert_eq!(files.finished.load(Ordering::SeqCst), 24);
    assert_eq!(store.data().service_resource_snapshot()?, Default::default());
    Ok(())
}

#[tokio::test]
async fn dropping_a_turn_during_target_selection_refuses_an_orphan_selection() -> anyhow::Result<()> {
    let (mut store, files) = fixture()?;
    for _ in 0..24 {
        tokio::time::timeout(
            WAIT,
            store.run_concurrent(async |accessor| {
                let turn = H::open_instructions(accessor).await.unwrap();
                let first = H::gather_initial(accessor, Resource::new_borrow(turn.rep()), initial())
                    .await
                    .unwrap();
                accessor
                    .with(|mut access| {
                        HostInstructionSelection::acknowledge(access.get(), Resource::new_borrow(first.rep()))
                    })
                    .unwrap();
                files.armed.store(true, Ordering::SeqCst);
                let selection = H::select_for_targets(accessor, Resource::new_borrow(turn.rep()), later());
                tokio::pin!(selection);
                tokio::select! {
                    value = &mut selection => panic!("selection must be held in the host filesystem: {value:?}"),
                    () = files.entered.notified() => {}
                }
                accessor
                    .with(|mut access| HostInstructionTurn::drop(access.get(), turn))
                    .unwrap();
                files.resume.notify_one();
                assert!(
                    matches!(selection.await, Err(wit::ContextError::Conflict)),
                    "a selection finishing after its owner drops must not outlive that owner"
                );
                assert!(
                    accessor
                        .with(|mut access| HostInstructionSelection::read(
                            access.get(),
                            Resource::new_borrow(first.rep())
                        ))
                        .is_err()
                );
            }),
        )
        .await??;
    }
    assert_eq!(files.paused.load(Ordering::SeqCst), 0);
    assert_eq!(files.finished.load(Ordering::SeqCst), 24);
    assert_eq!(store.data().service_resource_snapshot()?, Default::default());
    Ok(())
}

#[tokio::test]
async fn repeated_context_drop_releases_outstanding_selections_and_preserves_an_unrelated_turn() -> anyhow::Result<()> {
    let (mut store, _) = fixture()?;
    tokio::time::timeout(
        WAIT,
        store.run_concurrent(async |accessor| {
            let sibling = H::open_instructions(accessor).await.unwrap();
            let kept = H::gather_initial(accessor, Resource::new_borrow(sibling.rep()), initial())
                .await
                .unwrap();
            let expected = accessor
                .with(|mut access| HostInstructionSelection::read(access.get(), Resource::new_borrow(kept.rep())))
                .unwrap();
            assert!(
                expected
                    .model_context
                    .as_deref()
                    .unwrap()
                    .contains("Keep workspace rules.")
            );
            for _ in 0..24 {
                let turn = H::open_instructions(accessor).await.unwrap();
                let first = H::gather_initial(accessor, Resource::new_borrow(turn.rep()), initial())
                    .await
                    .unwrap();
                accessor
                    .with(|mut access| {
                        HostInstructionSelection::acknowledge(access.get(), Resource::new_borrow(first.rep()))
                    })
                    .unwrap();
                let mut selected = vec![first];
                for _ in 0..12 {
                    selected.push(
                        H::select_for_targets(accessor, Resource::new_borrow(turn.rep()), later())
                            .await
                            .unwrap(),
                    );
                }
                let explicitly_dropped = selected.pop().unwrap();
                let rep = explicitly_dropped.rep();
                accessor
                    .with(|mut access| HostInstructionSelection::drop(access.get(), explicitly_dropped))
                    .unwrap();
                assert!(matches!(
                    accessor.with(|mut access| HostInstructionSelection::read(access.get(), Resource::new_borrow(rep))),
                    Err(wit::ContextError::Conflict)
                ));
                accessor
                    .with(|mut access| HostInstructionTurn::drop(access.get(), turn))
                    .unwrap();
                for selection in selected {
                    assert!(matches!(
                        accessor.with(|mut access| HostInstructionSelection::read(
                            access.get(),
                            Resource::new_borrow(selection.rep())
                        )),
                        Err(wit::ContextError::Conflict)
                    ));
                    accessor
                        .with(|mut access| HostInstructionSelection::drop(access.get(), selection))
                        .unwrap();
                }
                assert_eq!(
                    accessor
                        .with(|mut access| HostInstructionSelection::read(
                            access.get(),
                            Resource::new_borrow(kept.rep())
                        ))
                        .unwrap()
                        .model_context,
                    expected.model_context
                );
            }
            accessor
                .with(|mut access| HostInstructionSelection::drop(access.get(), kept))
                .unwrap();
            accessor
                .with(|mut access| HostInstructionTurn::drop(access.get(), sibling))
                .unwrap();
        }),
    )
    .await??;
    assert_eq!(store.data().service_resource_snapshot()?, Default::default());
    Ok(())
}

#[tokio::test]
async fn cancelling_a_context_gather_future_releases_the_turn_lock_for_retry() -> anyhow::Result<()> {
    let (mut store, files) = fixture()?;
    for _ in 0..24 {
        tokio::time::timeout(
            WAIT,
            store.run_concurrent(async |accessor| {
                let turn = H::open_instructions(accessor).await.unwrap();
                files.armed.store(true, Ordering::SeqCst);
                {
                    let gather = H::gather_initial(accessor, Resource::new_borrow(turn.rep()), initial());
                    tokio::pin!(gather);
                    tokio::select! {
                        value = &mut gather => panic!("expected paused gather: {value:?}"),
                        () = files.entered.notified() => {}
                    }
                }
                let selection = H::gather_initial(accessor, Resource::new_borrow(turn.rep()), initial())
                    .await
                    .unwrap();
                accessor
                    .with(|mut access| {
                        HostInstructionSelection::acknowledge(access.get(), Resource::new_borrow(selection.rep()))
                    })
                    .unwrap();
                accessor
                    .with(|mut access| HostInstructionSelection::drop(access.get(), selection))
                    .unwrap();
                accessor
                    .with(|mut access| HostInstructionTurn::drop(access.get(), turn))
                    .unwrap();
            }),
        )
        .await??;
    }
    assert_eq!(files.paused.load(Ordering::SeqCst), 0);
    assert_eq!(files.cancelled.load(Ordering::SeqCst), 24);
    assert_eq!(store.data().service_resource_snapshot()?, Default::default());
    Ok(())
}
