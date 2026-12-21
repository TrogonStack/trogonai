use super::*;
use trogonai_harness_agent::portable_journal::Journal;
use trogonai_harness_wasmtime_host::durable_embed::trogonstack::trogonai::durable_journal_v1 as journal;
use wasmtime::component::{HasSelf, Resource};

async fn unbound_suspension_preserves_the_live_owner(direct_host_binding: bool) {
    let directory = Directory::new();
    let storage = native_store(&directory.0);
    let first = claim(storage.as_ref(), None, "unsupported-owner").await;
    let mut harness = Harness::new(Some((storage.store.clone(), first.clone())), false).await;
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
async fn unbound_guest_suspension_refuses_before_releasing_admitted_external_work() {
    unbound_suspension_preserves_the_live_owner(false).await;
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-durable-embed.wasm")]
#[tokio::test]
async fn direct_host_binding_suspension_refuses_before_releasing_admitted_external_work() {
    unbound_suspension_preserves_the_live_owner(true).await;
}
