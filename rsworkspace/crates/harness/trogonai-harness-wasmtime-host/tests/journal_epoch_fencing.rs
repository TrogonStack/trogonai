//! Host-issued journal grants remain fenced after trusted takeover.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;

use trogonai_harness_host::journal::{JournalId, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Mode, PrivateStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{ContentHash, SessionId};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::guest_journal::{
    self as wit, HostHostJournal, HostHostJournalWithStore, HostWithStore,
};
use trogonai_harness_wasmtime_host::guest_journal::JournalAuthority;
use trogonai_harness_wasmtime_host::native_journal::NativeJournalStore;
use trogonai_harness_wasmtime_host::{HostState, StoreScope, engine};
use wasmtime::component::{HasSelf, Resource};

type H = HasSelf<HostState>;

struct Fixture {
    store: wasmtime::Store<HostState>,
    handle: Resource<wit::HostJournal>,
    native: Arc<NativeJournalStore>,
    scope: StoreScope,
    id: JournalId,
}

async fn fixture() -> anyhow::Result<Fixture> {
    let native = Arc::new(NativeJournalStore::new(
        PrivateStore::new(MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR)),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
    ));
    let id = JournalId::new("takeover-fencing")?;
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let grant = JournalAuthority::new(scope.clone(), SessionId::new("root")?, native.clone(), id.clone()).await?;
    let state = HostState::in_memory()
        .with_store_scope(scope.clone())
        .with_journal_authority(grant);
    let mut store = wasmtime::Store::new(&engine()?, state);
    let handle = store
        .run_concurrent(async |accessor| H::open(accessor, "root".into()).await)
        .await?
        .map_err(|error| anyhow::anyhow!("open original grant: {error:?}"))?;
    Ok(Fixture {
        store,
        handle,
        native,
        scope,
        id,
    })
}

#[tokio::test]
async fn takeover_does_not_let_a_retained_guest_handle_learn_the_new_writer_epoch() -> anyhow::Result<()> {
    let mut fixture = fixture().await?;
    let taken = fixture.native.takeover(&fixture.id).await?;
    let rep = fixture.handle.rep();
    fixture
        .store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::load(accessor, Resource::new_borrow(rep), 1024, 8).await,
                Err(wit::JournalError::Fenced)
            ));
        })
        .await?;
    <HostState as HostHostJournal>::drop(fixture.store.data_mut(), fixture.handle)?;
    let grant = JournalAuthority::new(
        fixture.scope.clone(),
        SessionId::new("root")?,
        fixture.native.clone(),
        fixture.id.clone(),
    )
    .await?;
    fixture.store.data_mut().grant_journal_authority(grant);
    fixture
        .store
        .run_concurrent(async |accessor| {
            let handle = H::open(accessor, "root".into()).await.unwrap();
            let loaded = H::load(accessor, Resource::new_borrow(handle.rep()), 1024, 8)
                .await
                .unwrap();
            assert_eq!(loaded.position.epoch, taken.epoch.get());
            let next = H::append(
                accessor,
                Resource::new_borrow(handle.rep()),
                loaded.position,
                b"new host writer".to_vec(),
            )
            .await
            .unwrap();
            assert_eq!(next.epoch, taken.epoch.get());
            let bytes = b"current host blob";
            let digest = ContentHash::of(bytes).as_bytes().to_vec();
            H::put_blob(
                accessor,
                Resource::new_borrow(handle.rep()),
                digest.clone(),
                bytes.to_vec(),
            )
            .await
            .unwrap();
            assert_eq!(
                H::get_blob(accessor, Resource::new_borrow(handle.rep()), digest)
                    .await
                    .unwrap(),
                Some(bytes.to_vec())
            );
            accessor
                .with(|mut access| <HostState as HostHostJournal>::drop(access.get(), handle))
                .unwrap();
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_retained_guest_handle_cannot_append_with_a_guessed_takeover_cursor() -> anyhow::Result<()> {
    let mut fixture = fixture().await?;
    let taken = fixture.native.takeover(&fixture.id).await?;
    let rep = fixture.handle.rep();
    fixture
        .store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::append(
                    accessor,
                    Resource::new_borrow(rep),
                    wit::Cursor {
                        epoch: taken.epoch.get(),
                        sequence: taken.sequence.get(),
                    },
                    b"obsolete guest must not publish".to_vec(),
                )
                .await,
                Err(wit::JournalError::Fenced)
            ));
        })
        .await?;
    assert!(
        fixture
            .native
            .load(&fixture.id, LoadBounds::default())
            .await?
            .events
            .is_empty()
    );
    Ok(())
}

#[tokio::test]
async fn a_retained_guest_handle_cannot_publish_a_blob_after_takeover() -> anyhow::Result<()> {
    let mut fixture = fixture().await?;
    fixture.native.takeover(&fixture.id).await?;
    let bytes = b"obsolete blob";
    let digest = ContentHash::of(bytes);
    let rep = fixture.handle.rep();
    fixture
        .store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::put_blob(
                    accessor,
                    Resource::new_borrow(rep),
                    digest.as_bytes().to_vec(),
                    bytes.to_vec(),
                )
                .await,
                Err(wit::JournalError::Fenced)
            ));
        })
        .await?;
    assert!(fixture.native.get_blob(&fixture.id, &digest).await?.is_none());
    Ok(())
}

#[tokio::test]
async fn an_old_host_grant_cannot_mint_new_guest_handles_after_takeover() -> anyhow::Result<()> {
    let mut fixture = fixture().await?;
    fixture.native.takeover(&fixture.id).await?;
    fixture
        .store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::open(accessor, "root".into()).await,
                Err(wit::JournalError::Fenced)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_retained_guest_handle_cannot_checkpoint_with_a_guessed_takeover_cursor() -> anyhow::Result<()> {
    let mut fixture = fixture().await?;
    let taken = fixture.native.takeover(&fixture.id).await?;
    let rep = fixture.handle.rep();
    fixture
        .store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::checkpoint(
                    accessor,
                    Resource::new_borrow(rep),
                    wit::Cursor {
                        epoch: taken.epoch.get(),
                        sequence: taken.sequence.get(),
                    },
                    b"obsolete snapshot".to_vec(),
                )
                .await,
                Err(wit::JournalError::Fenced)
            ));
        })
        .await?;
    assert!(
        fixture
            .native
            .load(&fixture.id, LoadBounds::default())
            .await?
            .snapshot
            .is_none()
    );
    Ok(())
}

#[tokio::test]
async fn a_retained_guest_handle_cannot_read_blobs_after_takeover() -> anyhow::Result<()> {
    let mut fixture = fixture().await?;
    let bytes = b"retained host blob";
    let digest = ContentHash::of(bytes);
    fixture.native.put_blob(&fixture.id, &digest, bytes).await?;
    fixture.native.takeover(&fixture.id).await?;
    let rep = fixture.handle.rep();
    fixture
        .store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::get_blob(accessor, Resource::new_borrow(rep), digest.as_bytes().to_vec(),).await,
                Err(wit::JournalError::Fenced)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn memory_blob_access_uses_the_same_epoch_as_journal_writes() -> anyhow::Result<()> {
    let store = MemoryJournalStore::default();
    let id = JournalId::new("memory-epoch-blob")?;
    let original = store.load(&id, LoadBounds::default()).await?.cursor;
    let bytes = b"current blob";
    let digest = ContentHash::of(bytes);
    store.put_blob_at_epoch(&id, original.epoch, &digest, bytes).await?;
    let taken = store.takeover(&id)?;
    assert_eq!(
        store.put_blob_at_epoch(&id, original.epoch, &digest, bytes).await,
        Err(JournalStoreError::Fenced)
    );
    assert_eq!(
        store.get_blob_at_epoch(&id, original.epoch, &digest).await,
        Err(JournalStoreError::Fenced)
    );
    assert_eq!(
        store.get_blob_at_epoch(&id, taken.epoch, &digest).await?,
        Some(bytes.to_vec())
    );
    store.put_blob_at_epoch(&id, taken.epoch, &digest, bytes).await?;
    Ok(())
}
