#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

use super::*;
use trogonai_harness_agent::portable_journal::Journal;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{HostProviderBinding, ProviderId};
use trogonai_harness_wasmtime_host::durable_bound_embed::trogonstack::trogonai_provider::host_provider_binding as provider_binding;
use trogonai_harness_wasmtime_host::durable_embed::trogonstack::trogonai::durable_journal_v1 as journal;
use trogonai_harness_wasmtime_host::host_provider_service::DurableProviderRegistration;
use trogonai_harness_wasmtime_host::{HostProviderLease, HostProviderService, LeaseGeneration, ProviderLeaseBinding};
use wasmtime::component::{HasSelf, Resource};

fn registered_binding() -> HostProviderBinding {
    HostProviderBinding::new(ContentHash::of(b"controlled durable host-provider registration v1"))
}

fn registered_binding_words() -> (u64, u64, u64, u64) {
    let digest = registered_binding().digest();
    let chunks = digest.as_bytes().as_chunks::<8>().0;
    (
        u64::from_le_bytes(chunks[0]),
        u64::from_le_bytes(chunks[1]),
        u64::from_le_bytes(chunks[2]),
        u64::from_le_bytes(chunks[3]),
    )
}

fn registered_provider_service(activity: Arc<Activity>, scope: StoreScope) -> Arc<HostProviderService> {
    Arc::new(
        HostProviderService::new(
            ProviderId::Gateway,
            Arc::new(Provider(activity)),
            HostProviderLease::new(ProviderLeaseBinding::new(
                ProviderId::Gateway,
                LeaseGeneration::new(1),
                None,
            )),
            Arc::new(FixedClock::new()),
        )
        .with_durable_registration(DurableProviderRegistration::new(
            registered_binding(),
            scope,
            ModelId::new("rust/test1").unwrap(),
        )),
    )
}

async fn new_registered_unbound(
    registration: Option<(Arc<DurableJournalStore>, WorkerClaim)>,
    approval: bool,
) -> Harness {
    assert_ne!(
        std::env::var(support::ALLOW_STALE_ENV).ok().as_deref(),
        Some("1"),
        "legacy guest regression requires fresh official component provenance",
    );
    let (engine, component) = component();
    let activity = Arc::new(Activity::default());
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let host = HostState::with_policy(ToolHost {
        activity: activity.clone(),
        registration,
    })
    .with_store_scope(scope.clone())
    .with_available_capabilities([
        Capability::ConfigStore,
        Capability::SessionStore,
        Capability::PromptHistory,
        Capability::ResultStore,
        Capability::ToolCatalog,
        Capability::ToolCall,
        Capability::WorkspaceInfo,
    ])
    .with_provider_service(registered_provider_service(activity.clone(), scope.clone()));
    let mut store = store(engine, host);
    let instance =
        durable_embed::DurableEmbed::instantiate_async(&mut store, component, &durable_embed_linker(engine).unwrap())
            .await
            .unwrap();
    Harness {
        store,
        instance,
        activity,
        scope,
        events: None,
        tool_started: false,
        leave_permission_pending: approval,
    }
}

async fn registered_current_host_cannot_upgrade_captured_unbound(direct_host_binding: bool) {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "unsupported-owner").await;
    let mut harness = new_registered_unbound(Some((storage.store.clone(), first.clone())), false).await;
    let (session, id) = harness.open().await;
    harness.grant(storage.clone(), id.clone(), first.clone());
    let worker = harness
        .attach(session)
        .await
        .expect("actual current journal owner attaches");
    harness.prompt(session).await;
    harness.pending(session).await;
    harness
        .wait_for_activity(session, |activity| activity.admitted.load(Ordering::SeqCst) == 1)
        .await;

    let assert_live = |activity: &Activity| {
        assert_eq!(activity.requests.lock().unwrap().len(), 1);
        assert_eq!(activity.calls.lock().unwrap().len(), 1);
        assert_eq!(activity.remote_dispatches.load(Ordering::SeqCst), 1);
        assert_eq!(activity.admitted.load(Ordering::SeqCst), 1);
        assert_eq!(activity.live.load(Ordering::SeqCst), 1);
        assert_eq!(activity.dropped.load(Ordering::SeqCst), 0);
        assert_eq!(activity.streams.load(Ordering::SeqCst), 1);
        assert!(!activity.token.lock().unwrap().as_ref().unwrap().is_cancelled());
    };
    assert_live(&harness.activity);
    storage
        .check(&first)
        .expect("original admitted execution claim is current");
    assert_eq!(storage.settlement(&first).await.unwrap(), None);
    let acknowledged = storage.load(&journal_id(), LoadBounds::default()).await.unwrap();
    let original = Journal::open(storage.store.clone(), journal_id()).await.unwrap();
    let original = original.state().clone();
    let open = original.open_turn().expect("real admitted external work is retained");
    assert!(!open.is_yielded());
    assert_eq!(open.checkpoint().authority.credential_source, None);
    assert_eq!(open.checkpoint().authority.credential_identity, None);
    assert_eq!(
        open.ambiguous_calls().cloned().collect::<Vec<_>>(),
        vec![operation().call]
    );
    assert!(original.external_operations().iter().any(|retained| {
        retained.registration() == &operation() && matches!(retained.dispatch_state(), DispatchState::Accepted(_))
    }));

    let current = harness
        .store
        .run_concurrent(async |accessor| {
            <HasSelf<HostState> as provider_binding::HostWithStore<HostState>>::current_binding(accessor).await
        })
        .await
        .unwrap()
        .expect("actual registered host metadata remains available");
    assert_eq!(
        current,
        Some(registered_binding_words()),
        "current real HostState service supports a binding despite captured source/id None"
    );
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        acknowledged,
        "reading current metadata must not upgrade captured checkpoint authority"
    );
    assert_live(&harness.activity);

    if direct_host_binding {
        let binding = journal::Host::open(harness.store.data_mut(), id.as_str().to_owned()).unwrap();
        let refused = harness
            .store
            .run_concurrent(async |accessor| {
                <HasSelf<HostState> as journal::HostBindingWithStore<HostState>>::suspend(
                    accessor,
                    Resource::new_borrow(binding.rep()),
                )
                .await
            })
            .await
            .unwrap();
        assert!(
            matches!(refused, Err(journal::BindingError::Unsupported)),
            "an actual host binding must refuse unsupported captured provider authority before transfer: {refused:?}"
        );
        journal::HostBinding::drop(harness.store.data_mut(), binding).unwrap();
    } else {
        let lifecycle = harness.instance.trogonstack_trogonai_durable_worker_v1();
        let refused = harness
            .store
            .run_concurrent(async |accessor| lifecycle.worker().call_suspend(accessor, worker).await)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(refused, Err(LifecycleError::Unsupported)),
            "an unbound provider cannot transfer an admitted pending owner: {refused:?}"
        );
    }

    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        acknowledged,
        "refusal must retain exact cursor, snapshot and event bytes without a yield"
    );
    let retained = Journal::open(storage.store.clone(), journal_id()).await.unwrap();
    assert_eq!(
        retained.state(),
        &original,
        "refusal must preserve checkpoint, ambiguous calls, accepted work and ownership state"
    );
    drop(retained);
    storage
        .check(&first)
        .expect("refusal cannot fence the original current claim");
    assert_eq!(storage.settlement(&first).await.unwrap(), None);
    assert_live(&harness.activity);

    let lifecycle = harness.instance.trogonstack_trogonai_durable_worker_v1();
    let repeated = harness
        .store
        .run_concurrent(async |accessor| lifecycle.worker().call_suspend(accessor, worker).await)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(repeated, Err(LifecycleError::Unsupported)),
        "refused guest owner must remain attached rather than suspended or closed: {repeated:?}"
    );
    assert_eq!(
        storage.load(&journal_id(), LoadBounds::default()).await.unwrap(),
        acknowledged
    );
    storage
        .check(&first)
        .expect("repeated refusal cannot release the current claim");
    assert_eq!(storage.settlement(&first).await.unwrap(), None);
    assert_live(&harness.activity);
    let agent = harness.instance.trogonstack_trogonai_agent();
    let status = harness
        .store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_command_status(accessor, session, "turn".into())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status.disposition, Disposition::Pending);

    let cancelled = harness
        .store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_cancel(accessor, session, "cancel-after-refusal".into())
                .await
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.disposition, Disposition::Accepted);
    harness.released().await;
    assert_eq!(harness.activity.live.load(Ordering::SeqCst), 0);
    assert_eq!(harness.activity.dropped.load(Ordering::SeqCst), 1);
    assert_eq!(harness.activity.calls.lock().unwrap().len(), 1);
    worker.resource_drop_async(&mut harness.store).await.unwrap();
    session.resource_drop_async(&mut harness.store).await.unwrap();
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn guest_suspension_cannot_upgrade_captured_unbound_authority_from_current_registered_host() {
    let Some(_artifact) = support::required_component("trogonai-durable-embed.wasm") else {
        return;
    };
    registered_current_host_cannot_upgrade_captured_unbound(false).await;
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn authoritative_host_suspension_cannot_upgrade_captured_unbound_authority_from_current_registered_host() {
    let Some(_artifact) = support::required_component("trogonai-durable-embed.wasm") else {
        return;
    };
    registered_current_host_cannot_upgrade_captured_unbound(true).await;
}
