//! Public disk and built-component acceptance for host-authorized durable queues.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/native_image_disk.rs"]
mod native_image_disk;
mod support;
#[allow(dead_code, reason = "shared disk fixture also supports ACP and role acceptance")]
#[path = "support/wasm_restart_disk.rs"]
mod wasm_restart_disk;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_host::Mode;
use trogonai_harness_host::journal::MAX_LOAD_BYTES;
use trogonai_harness_host::journal::{JournalId, JournalStore, JournalStoreError, LoadBounds};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, LeafName, PrivateStore};
use trogonai_harness_host_native::{BlockingTimer, SystemClock};
use trogonai_harness_session::durable_state::{DurableHistory, DurableSessionPreferences, DurableSessionState};
use trogonai_harness_session::durable_state_codec::encode_state;
use trogonai_harness_types::history::{AssistantHistoryTurn, HistoryTurn};
use trogonai_harness_types::{ContentHash, FinishReason, ModelId, ProviderCompletion, SessionId};
use trogonai_harness_types::{UnixMillis, UserTurn};
use trogonai_harness_wasmtime_host::SessionBackend;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::guest_journal::{
    self as wit, HostHostJournal, HostHostJournalWithStore, HostWithStore,
};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::Disposition;
use trogonai_harness_wasmtime_host::guest_journal::JournalAuthority;
use trogonai_harness_wasmtime_host::native_journal::NativeJournalStore;
use trogonai_harness_wasmtime_host::{
    HostProviderBackend, HostState, HostStores, NativeCapabilityOptions, embed, embed_linker, engine, store,
};
use wasm_restart_disk::Disk;
use wasmtime::component::{Component, ResourceAny};
use wasmtime::component::{HasSelf, Resource};

async fn journal(disk: &Disk) -> anyhow::Result<Arc<NativeJournalStore>> {
    let directory = PrivateStore::new(trogonai_harness_host_native::open_private_dir(&disk.root)?);
    let directory = directory.child(&LeafName::new("component-journals")?).await?;
    Ok(Arc::new(NativeJournalStore::new(
        directory,
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
    )))
}

#[tokio::test]
async fn generated_journal_resource_requires_exact_host_grant_and_releases_its_budget() -> anyhow::Result<()> {
    type H = HasSelf<HostState>;
    let disk = Disk::new()?;
    let scope = disk.scope();
    let grant = JournalAuthority::new(
        scope.clone(),
        SessionId::new("root")?,
        journal(&disk).await?,
        JournalId::new("exact-grant")?,
    )
    .await?;
    let state = HostState::in_memory()
        .with_store_scope(scope)
        .with_persistence_resource_limit(1);
    let mut guest = wasmtime::Store::new(&engine()?, state);
    guest
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::open(accessor, "root".into()).await,
                Err(wit::JournalError::Unauthorized)
            ));
        })
        .await?;
    guest.data_mut().grant_journal_authority(grant.clone());
    let rep = guest
        .run_concurrent(async |accessor| {
            for session in ["different", "../root"] {
                assert!(matches!(
                    H::open(accessor, session.into()).await,
                    Err(wit::JournalError::Unauthorized)
                ));
            }
            let handle = H::open(accessor, "root".into()).await.unwrap();
            assert!(matches!(
                H::open(accessor, "root".into()).await,
                Err(wit::JournalError::Unavailable)
            ));
            let rep = handle.rep();
            let loaded = H::load(accessor, Resource::new_borrow(rep), 1024, 8).await.unwrap();
            let cursor = H::append(
                accessor,
                Resource::new_borrow(rep),
                loaded.position,
                b"bound event".to_vec(),
            )
            .await
            .unwrap();
            assert_eq!(cursor.sequence, 1);
            assert!(matches!(
                H::load(accessor, Resource::new_borrow(rep), 0, 8).await,
                Err(wit::JournalError::Invalid)
            ));
            rep
        })
        .await?;
    <HostState as HostHostJournal>::drop(guest.data_mut(), Resource::new_own(rep))?;
    guest
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::load(accessor, Resource::new_borrow(rep), 1024, 8).await,
                Err(wit::JournalError::Unauthorized)
            ));
            let handle = H::open(accessor, "root".into()).await.unwrap();
            accessor
                .with(|mut access| <HostState as HostHostJournal>::drop(access.get(), handle))
                .unwrap();
        })
        .await?;
    let mut other = wasmtime::Store::new(
        &engine()?,
        HostState::in_memory()
            .with_store_scope(disk.scope())
            .with_journal_authority(grant),
    );
    other
        .run_concurrent(async |accessor| {
            assert!(matches!(
                H::open(accessor, "root".into()).await,
                Err(wit::JournalError::Unauthorized)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn replacing_the_host_journal_grant_revokes_previously_issued_resources() -> anyhow::Result<()> {
    type H = HasSelf<HostState>;
    let disk = Disk::new()?;
    let scope = disk.scope();
    let session = SessionId::new("root")?;
    let id = JournalId::new("revoked-journal")?;
    let backend = journal(&disk).await?;
    let grant = JournalAuthority::new(scope.clone(), session.clone(), backend.clone(), id.clone()).await?;
    let replacements = [
        JournalAuthority::new(
            scope.clone(),
            session.clone(),
            backend.clone(),
            JournalId::new("replacement-namespace")?,
        )
        .await?,
        JournalAuthority::new(scope.clone(), session, journal(&disk).await?, id.clone()).await?,
    ];
    let mut guest = wasmtime::Store::new(&engine()?, HostState::in_memory().with_store_scope(scope));
    for replacement in replacements {
        guest.data_mut().grant_journal_authority(grant.clone());
        let handle = guest
            .run_concurrent(async |accessor| H::open(accessor, "root".into()).await)
            .await?
            .map_err(|error| anyhow::anyhow!("grant: {error:?}"))?;
        let rep = handle.rep();
        let cursor = guest
            .run_concurrent(async |accessor| H::load(accessor, Resource::new_borrow(rep), 1024, 8).await)
            .await?
            .map_err(|error| anyhow::anyhow!("load: {error:?}"))?
            .position;
        guest.data_mut().grant_journal_authority(replacement);
        guest
            .run_concurrent(async |accessor| {
                assert!(
                    matches!(
                        H::load(accessor, Resource::new_borrow(rep), 1024, 8).await,
                        Err(wit::JournalError::Unauthorized)
                    ),
                    "a replaced native grant must revoke the retained read capability"
                );
                assert!(
                    matches!(
                        H::append(
                            accessor,
                            Resource::new_borrow(rep),
                            cursor,
                            b"must-not-publish".to_vec()
                        )
                        .await,
                        Err(wit::JournalError::Unauthorized)
                    ),
                    "a replaced native grant must revoke the retained writer capability"
                );
            })
            .await?;
        <HostState as HostHostJournal>::drop(guest.data_mut(), handle)?;
        assert!(backend.load(&id, LoadBounds::default()).await?.events.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn native_disk_journal_reopen_preserves_retry_compaction_and_fences_stale_writers() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let id = JournalId::new("disk-contract")?;
    let first = journal(&disk).await?;
    let empty = first.load(&id, LoadBounds::default()).await?;
    let cursor = first.append(&id, empty.cursor, b"event-one").await?;
    assert_eq!(first.append(&id, empty.cursor, b"event-one").await?, cursor);
    assert_eq!(
        first.append(&id, empty.cursor, b"different").await,
        Err(JournalStoreError::ConflictingAppend)
    );
    first.checkpoint(&id, cursor, b"snapshot-one").await?;
    let digest = ContentHash::of(b"blob");
    first.put_blob(&id, &digest, b"blob").await?;
    drop(first);
    let reopened = journal(&disk).await?;
    let loaded = reopened.load(&id, LoadBounds::default()).await?;
    assert_eq!(loaded.cursor, cursor);
    assert_eq!(loaded.snapshot.as_deref(), Some(b"snapshot-one".as_slice()));
    assert!(loaded.events.is_empty());
    assert_eq!(reopened.append(&id, empty.cursor, b"event-one").await?, cursor);
    assert_eq!(reopened.get_blob(&id, &digest).await?, Some(b"blob".to_vec()));
    let taken = reopened.takeover(&id).await?;
    assert!(taken.epoch > cursor.epoch);
    assert_eq!(
        reopened.append(&id, cursor, b"stale").await,
        Err(JournalStoreError::Fenced)
    );
    let next = reopened.append(&id, taken, b"event-two").await?;
    let again = journal(&disk).await?;
    let loaded = again.load(&id, LoadBounds::default()).await?;
    assert_eq!(loaded.cursor, next);
    assert_eq!(loaded.events, vec![b"event-two".to_vec()]);
    assert_eq!(
        again.load(&id, LoadBounds::new(1, 1)?).await,
        Err(JournalStoreError::TooLarge)
    );
    Ok(())
}

#[tokio::test]
async fn a_truncated_persisted_journal_is_refused_without_overwriting_its_evidence() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let id = JournalId::new("truncated-record")?;
    let first = journal(&disk).await?;
    let initial = first.load(&id, LoadBounds::default()).await?;
    let current = first.append(&id, initial.cursor, b"durable-event").await?;
    drop(first);
    let path = disk
        .root
        .join("component-journals")
        .join(format!("{}.journal", ContentHash::of(id.as_str().as_bytes())));
    let mut bytes = std::fs::read(&path)?;
    bytes.pop().expect("the persisted record is not empty");
    std::fs::write(&path, &bytes)?;
    let reopened = journal(&disk).await?;
    assert_eq!(
        reopened.load(&id, LoadBounds::default()).await,
        Err(JournalStoreError::Invalid)
    );
    assert_eq!(
        reopened.append(&id, current, b"must-not-replace").await,
        Err(JournalStoreError::Invalid)
    );
    assert_eq!(
        std::fs::read(&path)?,
        bytes,
        "a refused journal must retain the malformed primary evidence"
    );
    Ok(())
}

#[tokio::test]
async fn native_journal_blob_budget_bounds_the_aggregate_and_preserves_exact_retries() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let id = JournalId::new("bounded-blobs")?;
    let first = vec![b'a'; MAX_LOAD_BYTES / 2 + 1];
    let second = vec![b'b'; MAX_LOAD_BYTES / 2 + 1];
    let first_digest = ContentHash::of(&first);
    let second_digest = ContentHash::of(&second);
    let backend = journal(&disk).await?;
    backend.put_blob(&id, &first_digest, &first).await?;
    assert_eq!(
        backend.put_blob(&id, &second_digest, &second).await,
        Err(JournalStoreError::TooLarge),
        "per-object bounds must not permit unbounded aggregate blob storage"
    );
    assert_eq!(
        backend.get_blob(&id, &second_digest).await?,
        None,
        "a refused blob must never be published"
    );
    backend.put_blob(&id, &first_digest, &first).await?;
    drop(backend);
    let reopened = journal(&disk).await?;
    assert_eq!(reopened.get_blob(&id, &first_digest).await?, Some(first));
    assert_eq!(reopened.get_blob(&id, &second_digest).await?, None);
    let sibling = JournalId::new("separately-bounded-blobs")?;
    reopened.put_blob(&sibling, &second_digest, &second).await?;
    assert_eq!(reopened.get_blob(&sibling, &second_digest).await?, Some(second));
    Ok(())
}

#[tokio::test]
async fn a_journal_append_retry_cannot_acknowledge_an_unsynced_publication() -> anyhow::Result<()> {
    let directory = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let journal = NativeJournalStore::new(
        PrivateStore::new(directory.clone()),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
    );
    let id = JournalId::new("append-sync-failure")?;
    let empty = journal.load(&id, LoadBounds::default()).await?;
    directory.faults().fail_dir_sync();
    assert_eq!(
        journal.append(&id, empty.cursor, b"published-but-unsynced").await,
        Err(JournalStoreError::Unavailable)
    );
    assert_eq!(
        journal.append(&id, empty.cursor, b"published-but-unsynced").await,
        Err(JournalStoreError::Unavailable),
        "an exact retry cannot turn a failed namespace durability barrier into an acknowledgement"
    );
    directory.faults().heal();
    let acknowledged = journal.append(&id, empty.cursor, b"published-but-unsynced").await?;
    assert!(
        directory.faults().dir_syncs() > 0,
        "a successful retry must confirm namespace durability"
    );
    let loaded = journal.load(&id, LoadBounds::default()).await?;
    assert_eq!(loaded.cursor, acknowledged);
    assert_eq!(loaded.events, [b"published-but-unsynced".to_vec()]);
    Ok(())
}

#[tokio::test]
async fn a_journal_blob_retry_cannot_acknowledge_an_unsynced_publication() -> anyhow::Result<()> {
    let directory = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let journal = NativeJournalStore::new(
        PrivateStore::new(directory.clone()),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
    );
    let id = JournalId::new("blob-sync-failure")?;
    let bytes = b"published-blob";
    let digest = ContentHash::of(bytes);
    directory.faults().fail_dir_sync();
    assert_eq!(
        journal.put_blob(&id, &digest, bytes).await,
        Err(JournalStoreError::Unavailable)
    );
    assert_eq!(
        journal.put_blob(&id, &digest, bytes).await,
        Err(JournalStoreError::Unavailable),
        "reading the published blob does not certify its failed namespace sync"
    );
    directory.faults().heal();
    journal.put_blob(&id, &digest, bytes).await?;
    assert!(
        directory.faults().dir_syncs() > 0,
        "a successful blob retry must confirm namespace durability"
    );
    assert_eq!(journal.get_blob(&id, &digest).await?, Some(bytes.to_vec()));
    Ok(())
}

#[tokio::test]
async fn a_journal_load_cannot_certify_a_prefix_while_its_namespace_sync_still_fails() -> anyhow::Result<()> {
    let directory = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let journal = NativeJournalStore::new(
        PrivateStore::new(directory.clone()),
        Arc::new(SystemClock::new()),
        Arc::new(BlockingTimer),
        CancelToken::new(),
    );
    let id = JournalId::new("load-sync-failure")?;
    let empty = journal.load(&id, LoadBounds::default()).await?;
    directory.faults().fail_dir_sync();
    assert_eq!(
        journal.append(&id, empty.cursor, b"published-prefix").await,
        Err(JournalStoreError::Unavailable)
    );
    assert_eq!(
        journal.load(&id, LoadBounds::default()).await,
        Err(JournalStoreError::Unavailable),
        "reopening cannot certify a published prefix until its durability barrier succeeds"
    );
    directory.faults().heal();
    let loaded = journal.load(&id, LoadBounds::default()).await?;
    assert_eq!(loaded.events, [b"published-prefix".to_vec()]);
    assert!(directory.faults().dir_syncs() > 0);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_guest_refuses_conflicting_canonical_and_journal_history_without_work() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let backend = disk.backend().await?;
    let scope = disk.scope();
    let id = SessionId::new("conflicting-root")?;
    let mut canonical = DurableSessionState::new(
        id.clone(),
        scope.workspace().clone(),
        UnixMillis::new(0),
        DurableSessionPreferences::new(ModelId::new("rust/test1")?),
    );
    canonical.history = DurableHistory::new(vec![HistoryTurn::from(AssistantHistoryTurn::new(
        UserTurn::new("canonical input"),
        "canonical answer",
    ))]);
    let mut encoded = String::new();
    encode_state(&mut encoded, &canonical)?;
    backend
        .session_commit(&scope, id.as_str().to_owned(), encoded.into_bytes(), None)
        .await
        .map_err(|error| anyhow::anyhow!("canonical fixture: {error:?}"))?;
    let before = disk.state(id.as_str()).await?;
    let calls = Arc::new(AtomicUsize::new(0));
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(scope.clone())
    .with_provider_service(support::host_provider_service(Arc::new(Provider(calls.clone()))))
    .with_journal_authority(
        JournalAuthority::new(
            scope,
            id.clone(),
            journal(&disk).await?,
            JournalId::new("empty-journal-conflicts-with-history")?,
        )
        .await?,
    );
    state.admit_session_root(id.clone())?;
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-embed.wasm").expect("embed component"),
    )?;
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let result = guest
        .run_concurrent(async |accessor| {
            instance
                .trogonstack_trogonai_agent()
                .call_reopen(
                    accessor,
                    id.as_str().to_owned(),
                    Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()),
                )
                .await
        })
        .await??;
    assert!(
        result.is_err(),
        "conflicting acknowledged canonical history cannot be silently replaced by the journal"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(disk.state(id.as_str()).await?.history, before.history);
    Ok(())
}

struct Provider(Arc<AtomicUsize>);
#[async_trait]
impl HostProviderBackend for Provider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }
    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        let count = self.0.fetch_add(1, Ordering::SeqCst);
        assert!(count < 2, "queue recovery must not repeat a provider request");
        let expected = if count == 0 {
            "first queued input"
        } else {
            "second queued input"
        };
        assert!(format!("{:?}", request).contains(expected));
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::Content("queue answer".into())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some("queue answer".into()),
                finish_reason: Some(FinishReason::Stop),
                ..Default::default()
            }))),
        ])))
    }
}

async fn finished(
    guest: &mut wasmtime::Store<HostState>,
    instance: &embed::Embed,
    session: ResourceAny,
    request: &str,
) -> anyhow::Result<()> {
    let agent = instance.trogonstack_trogonai_agent();
    tokio::time::timeout(
        Duration::from_secs(20),
        guest.run_concurrent(async |accessor| {
            loop {
                let receipt = agent
                    .session()
                    .call_command_status(accessor, session, request.to_owned())
                    .await?;
                if receipt.disposition != Disposition::Pending {
                    anyhow::ensure!(
                        receipt.disposition == Disposition::Accepted,
                        "queue failed: {receipt:?}"
                    );
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await???;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_guest_reopens_disk_queue_without_implicit_work_and_drains_each_identity_once() -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let backend = disk.backend().await?;
    let scope = disk.scope();
    let journal_id = JournalId::new("host-selected-queue")?;
    let calls = Arc::new(AtomicUsize::new(0));
    let service = support::host_provider_service(Arc::new(Provider(calls.clone())));
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-embed.wasm").expect("embed component"),
    )?;
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend.clone()),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(scope.clone())
    .with_provider_service(service.clone());
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = guest
        .run_concurrent(async |accessor| {
            agent
                .call_open(accessor, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let id = guest
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await??;
    let id = SessionId::new(id)?;
    let disk_journal = journal(&disk).await?;
    guest.data_mut().grant_journal_authority(
        JournalAuthority::new(scope.clone(), id.clone(), disk_journal.clone(), journal_id.clone()).await?,
    );
    guest
        .run_concurrent(async |accessor| agent.session().call_attach_journal(accessor, session).await)
        .await??
        .map_err(|error| anyhow::anyhow!("attach: {error:?}"))?;
    for (request, text) in [
        ("one", "first queued input"),
        ("one", "first queued input"),
        ("two", "second queued input"),
    ] {
        let receipt = guest
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_follow_up(accessor, session, request.into(), text.into(), Vec::new())
                    .await
            })
            .await??;
        assert_eq!(receipt.disposition, Disposition::Accepted);
    }
    let changed = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_follow_up(accessor, session, "one".into(), "changed input".into(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(changed.disposition, Disposition::Rejected);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    drop(guest);
    drop(disk_journal);
    drop(backend);
    drop(scope);
    let backend = disk.backend().await?;
    let disk_journal = journal(&disk).await?;
    disk_journal.takeover(&journal_id).await?;
    let reopened_scope = disk.scope();
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(reopened_scope.clone())
    .with_provider_service(service)
    .with_journal_authority(
        JournalAuthority::new(reopened_scope, id.clone(), disk_journal.clone(), journal_id.clone()).await?,
    );
    state.admit_session_root(id.clone())?;
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = guest
        .run_concurrent(async |accessor| {
            agent
                .call_reopen(
                    accessor,
                    id.as_str().to_owned(),
                    Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()),
                )
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("reopen: {error:?}"))?;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let pending = guest
        .run_concurrent(async |accessor| agent.session().call_pending_inputs(accessor, session).await)
        .await??
        .map_err(|error| anyhow::anyhow!("pending: {error:?}"))?;
    assert_eq!(pending, ["follow_up/one", "follow_up/two"]);
    let unchanged = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_follow_up(accessor, session, "one".into(), "first queued input".into(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(unchanged.disposition, Disposition::Accepted);
    let changed = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_follow_up(accessor, session, "one".into(), "changed input".into(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(changed.disposition, Disposition::Rejected);
    for (index, input) in pending.iter().enumerate() {
        let request = format!("drain-{index}");
        let receipt = guest
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_run_pending(accessor, session, request.clone(), input.clone())
                    .await
            })
            .await??;
        assert_eq!(receipt.disposition, Disposition::Pending);
        finished(&mut guest, &instance, session, &request).await?;
        let receipt = guest
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_command_status(accessor, session, request.clone())
                    .await
            })
            .await??;
        assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
        let replay = guest
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_run_pending(accessor, session, request, input.clone())
                    .await
            })
            .await??;
        assert_eq!(replay.disposition, Disposition::Rejected);
    }
    let pending = guest
        .run_concurrent(async |accessor| agent.session().call_pending_inputs(accessor, session).await)
        .await??
        .map_err(|error| anyhow::anyhow!("pending: {error:?}"))?;
    assert!(pending.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    drop(guest);
    drop(disk_journal);
    let backend = disk.backend().await?;
    let disk_journal = journal(&disk).await?;
    disk_journal.takeover(&journal_id).await?;
    let completed_scope = disk.scope();
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(completed_scope.clone())
    .with_provider_service(support::host_provider_service(Arc::new(Provider(calls.clone()))))
    .with_journal_authority(JournalAuthority::new(completed_scope, id.clone(), disk_journal, journal_id).await?);
    state.admit_session_root(id.clone())?;
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = guest
        .run_concurrent(async |accessor| {
            agent
                .call_reopen(
                    accessor,
                    id.as_str().to_owned(),
                    Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()),
                )
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("completed-turn reopen: {error:?}"))?;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "completed-turn reopen must not call the provider"
    );
    let pending = guest
        .run_concurrent(async |accessor| agent.session().call_pending_inputs(accessor, session).await)
        .await??
        .map_err(|error| anyhow::anyhow!("completed pending: {error:?}"))?;
    assert!(
        pending.is_empty(),
        "completed follow-ups must not become pending after restart"
    );
    let unchanged = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_follow_up(accessor, session, "one".into(), "first queued input".into(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(unchanged.disposition, Disposition::Accepted);
    let changed = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_follow_up(
                    accessor,
                    session,
                    "one".into(),
                    "changed completed input".into(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(changed.disposition, Disposition::Rejected);
    for input in ["follow_up/one", "follow_up/two"] {
        let replay = guest
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_run_pending(accessor, session, format!("completed-replay/{input}"), input.to_owned())
                    .await
            })
            .await??;
        assert_eq!(
            replay.disposition,
            Disposition::Rejected,
            "a completed input cannot run after reopen"
        );
    }
    let pending = guest
        .run_concurrent(async |accessor| agent.session().call_pending_inputs(accessor, session).await)
        .await??
        .map_err(|error| anyhow::anyhow!("completed pending replay: {error:?}"))?;
    assert!(pending.is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let state = disk.state(id.as_str()).await?;
    assert_eq!(state.id, id);
    let turns = state.history.turns();
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].user().expect("first user").text.as_str(), "first queued input");
    assert_eq!(
        turns[1].user().expect("second user").text.as_str(),
        "second queued input"
    );
    Ok(())
}

struct ProjectionFailure {
    native: Arc<trogonai_harness_wasmtime_host::NativeSessionBackend>,
    after_write: bool,
    injected: AtomicBool,
}

impl trogonai_harness_wasmtime_host::SessionBackend for ProjectionFailure {
    fn requires_root_admission(&self) -> bool {
        self.native.requires_root_admission()
    }
    fn session_load(
        &self,
        scope: &trogonai_harness_wasmtime_host::StoreScope,
        id: String,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<
            Option<trogonai_harness_wasmtime_host::core::trogonstack::trogonai::types::VersionedBytes>,
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError,
        >,
    > {
        self.native.session_load(scope, id)
    }
    fn session_commit(
        &self,
        scope: &trogonai_harness_wasmtime_host::StoreScope,
        id: String,
        value: Vec<u8>,
        revision: Option<Vec<u8>>,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<Vec<u8>, trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError>,
    > {
        let completed = wasm_restart_disk::decode(&value).is_ok_and(|state| !state.history.turns().is_empty());
        let inject = completed && !self.injected.swap(true, Ordering::SeqCst);
        if inject && !self.after_write {
            return Box::pin(async {
                Err(trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError::Unavailable)
            });
        }
        let operation = self.native.session_commit(scope, id, value, revision);
        Box::pin(async move {
            let result = operation.await?;
            if inject {
                return Err(trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError::Unavailable);
            }
            Ok(result)
        })
    }
    fn session_list(
        &self,
        scope: &trogonai_harness_wasmtime_host::StoreScope,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<
            Vec<trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionMetadata>,
            trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError,
        >,
    > {
        self.native.session_list(scope)
    }
    fn session_remove(
        &self,
        scope: &trogonai_harness_wasmtime_host::StoreScope,
        id: String,
    ) -> trogonai_harness_wasmtime_host::StorageFuture<
        '_,
        Result<(), trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store::SessionError>,
    > {
        self.native.session_remove(scope, id)
    }
}

async fn projection_failure(after_write: bool) -> anyhow::Result<()> {
    let disk = Disk::new()?;
    let calls = Arc::new(AtomicUsize::new(0));
    let fault = Arc::new(ProjectionFailure {
        native: disk.backend().await?,
        after_write,
        injected: AtomicBool::new(false),
    });
    let scope = disk.scope();
    let state = HostState::native(
        HostStores::in_memory().with_sessions(fault.clone()),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(scope.clone())
    .with_provider_service(support::host_provider_service(Arc::new(Provider(calls.clone()))));
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-embed.wasm").expect("embed component"),
    )?;
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = guest
        .run_concurrent(async |accessor| {
            agent
                .call_open(accessor, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let id = guest
        .run_concurrent(async |accessor| agent.session().call_id(accessor, session).await)
        .await??;
    let id = SessionId::new(id)?;
    let journal_id = JournalId::new("projection-acknowledgement")?;
    guest.data_mut().grant_journal_authority(
        JournalAuthority::new(scope.clone(), id.clone(), journal(&disk).await?, journal_id.clone()).await?,
    );
    guest
        .run_concurrent(async |accessor| agent.session().call_attach_journal(accessor, session).await)
        .await??
        .map_err(|error| anyhow::anyhow!("attach: {error:?}"))?;
    let queued = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_follow_up(accessor, session, "one".into(), "first queued input".into(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(queued.disposition, Disposition::Accepted);
    let drain = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_run_pending(accessor, session, "drain".into(), "follow_up/one".into())
                .await
        })
        .await??;
    assert_eq!(drain.disposition, Disposition::Pending);
    let terminal = tokio::time::timeout(
        Duration::from_secs(20),
        guest.run_concurrent(async |accessor| {
            loop {
                let receipt = agent
                    .session()
                    .call_command_status(accessor, session, "drain".into())
                    .await?;
                if receipt.disposition != Disposition::Pending {
                    return Ok::<_, anyhow::Error>(receipt);
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await???;
    assert!(
        fault.injected.load(Ordering::SeqCst),
        "the injected boundary must be the canonical projection after the journal commit"
    );
    assert_eq!(
        terminal.disposition,
        Disposition::Rejected,
        "unacknowledged canonical projection cannot report success"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    drop(guest);
    drop(fault);
    drop(scope);
    assert_eq!(
        disk.state(id.as_str()).await?.history.turns().len(),
        usize::from(after_write)
    );
    let backend = disk.backend().await?;
    let journal_store = journal(&disk).await?;
    journal_store.takeover(&journal_id).await?;
    let scope = disk.scope();
    let state = HostState::native(
        HostStores::in_memory().with_sessions(backend),
        NativeCapabilityOptions::default().with_workspace_info(disk.info()),
    )
    .with_store_scope(scope.clone())
    .with_provider_service(support::host_provider_service(Arc::new(Provider(calls.clone()))))
    .with_journal_authority(JournalAuthority::new(scope, id.clone(), journal_store, journal_id).await?);
    state.admit_session_root(id.clone())?;
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = guest
        .run_concurrent(async |accessor| {
            agent
                .call_reopen(
                    accessor,
                    id.as_str().to_owned(),
                    Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()),
                )
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("recover projection: {error:?}"))?;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "recovery projects an acknowledged prefix without another provider request"
    );
    let pending = guest
        .run_concurrent(async |accessor| agent.session().call_pending_inputs(accessor, session).await)
        .await??
        .map_err(|error| anyhow::anyhow!("pending: {error:?}"))?;
    assert!(pending.is_empty());
    let replay = guest
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_run_pending(accessor, session, "replay".into(), "follow_up/one".into())
                .await
        })
        .await??;
    assert_eq!(replay.disposition, Disposition::Rejected);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let canonical = disk.state(id.as_str()).await?;
    assert_eq!(canonical.id, id);
    assert_eq!(canonical.history.turns().len(), 1);
    assert_eq!(
        canonical.history.turns()[0].user().expect("durable user").text,
        "first queued input"
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn journal_acknowledged_history_repairs_a_failed_canonical_projection_without_reexecution() -> anyhow::Result<()>
{
    projection_failure(false).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn lost_canonical_projection_ack_reopens_the_published_history_without_reexecution() -> anyhow::Result<()> {
    projection_failure(true).await
}
