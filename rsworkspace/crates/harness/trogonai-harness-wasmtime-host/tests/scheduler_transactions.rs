//! Scheduler resources exercise real canonical locking and record persistence.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;
use std::sync::Arc;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_subagent::communication::{AdmissionGrants, Ledger};
use trogonai_harness_subagent::{child_state, communication_store, create_store};
use trogonai_harness_subagent::{
    configuration::Configuration,
    control_store::Record,
    lifecycle::{Mode, State},
    name::SubagentName,
    notification::{NotificationPolicy, NotificationPolicyInput, StopCondition},
};
use trogonai_harness_types::{SessionId, UnixMillis, config::EffortName};
use trogonai_harness_wasmtime_host::StoreScope;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::scheduler_transactions::{
    self as wit, HostTransaction, HostTransactionWithStore, HostWithStore, RecordKind as K, TransactionError as E,
};
use trogonai_harness_wasmtime_host::{HostState, HostStores, NativeSessionBackend, engine};
use wasmtime::component::{HasSelf, Resource};
use wit::HostScopeLock;
fn control_record() -> Record {
    Record {
        child_id: SessionId::new("root").unwrap(),
        generation: 0,
        parent_id: None,
        mode: Mode::Persistent,
        configuration: Configuration {
            name: SubagentName::new("research").expect("a subagent name"),
            model: None,
            effort: Some(trogonai_harness_types::config::ReasoningEffort::Named(
                EffortName::new("future-tier").expect("an effort name"),
            )),
            permission_mode: PermissionMode::Yolo,
            notifications: NotificationPolicy::validated(NotificationPolicyInput {
                milestones: vec!["halfway".to_owned()],
                report_interval_ms: Some(1000),
                report_duration_ms: Some(5000),
                stop_conditions: vec![StopCondition::Terminal, StopCondition::DurationElapsed],
                ..NotificationPolicyInput::default()
            })
            .expect("a notification policy"),
            access: trogonai_harness_subagent::ChildAccess::Full,
            isolation: trogonai_harness_subagent::ChildIsolation::Shared,
        },
        state: State::Idle,
        archived_from: None,
        queue: Vec::new(),
        events: Vec::new(),
        operations: Vec::new(),
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(2),
        worktree: None,
    }
}

#[tokio::test]
async fn transaction_lock_readback_drop_and_identity_contract() -> anyhow::Result<()> {
    let native = support::native_session_store();
    for id in ["root", "other"] {
        native.commit_encoded(&support::durable_session(id, 1).1, None).await?;
    }
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    state.admit_session_configuration(SessionId::new("root")?, control_record().configuration)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store.data().admit_session_root(SessionId::new("root")?)?;
    let rep = store
        .run_concurrent(async |a| {
            for (parent, id) in [("root", "other"), ("root", "../root"), ("missing", "root")] {
                assert!(matches!(
                    <HasSelf<HostState> as HostWithStore<HostState>>::open(a, parent.into(), id.into(), true).await,
                    Err(E::Unauthorized)
                ));
            }
            let tx = <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into(), "root".into(), true)
                .await
                .unwrap();
            let rep = tx.rep();
            assert!(matches!(
                <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into(), "root".into(), true).await,
                Err(E::Busy)
            ));
            assert!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(
                    a,
                    Resource::new_borrow(rep),
                    K::Control
                )
                .await
                .unwrap()
                .is_none()
            );
            let mut wrong = control_record();
            wrong.child_id = SessionId::new("other").unwrap();
            assert!(matches!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::save(
                    a,
                    Resource::new_borrow(rep),
                    K::Control,
                    wrong.render().into_bytes()
                )
                .await,
                Err(E::InvalidRecord)
            ));
            let bytes = control_record().render().into_bytes();
            <HasSelf<HostState> as HostTransactionWithStore<HostState>>::save(
                a,
                Resource::new_borrow(rep),
                K::Control,
                bytes.clone(),
            )
            .await
            .unwrap();
            let record = <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(
                a,
                Resource::new_borrow(rep),
                K::Control,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(record.session_id, "root");
            assert_eq!(record.value, bytes);
            let mut reparented = control_record();
            reparented.parent_id = Some(SessionId::new("other").unwrap());
            assert!(matches!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::save(
                    a,
                    Resource::new_borrow(rep),
                    K::Control,
                    reparented.render().into_bytes()
                )
                .await,
                Err(E::Unauthorized)
            ));
            let reservation = trogonai_harness_subagent::create_store::Record::new(SessionId::new("root").unwrap())
                .render()
                .into_bytes();
            <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(
                a,
                Resource::new_borrow(rep),
                K::Reservation,
            )
            .await
            .unwrap();
            <HasSelf<HostState> as HostTransactionWithStore<HostState>>::save(
                a,
                Resource::new_borrow(rep),
                K::Reservation,
                reservation.clone(),
            )
            .await
            .unwrap();
            assert_eq!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(
                    a,
                    Resource::new_borrow(rep),
                    K::Reservation
                )
                .await
                .unwrap()
                .unwrap()
                .value,
                reservation
            );
            let ledger = trogonai_harness_subagent::communication::Ledger::new(SessionId::new("root").unwrap());
            let bytes = trogonai_harness_subagent::communication_store::encode_transport(&ledger).unwrap();
            <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(a, Resource::new_borrow(rep), K::Ledger)
                .await
                .unwrap();
            <HasSelf<HostState> as HostTransactionWithStore<HostState>>::save(
                a,
                Resource::new_borrow(rep),
                K::Ledger,
                bytes.clone(),
            )
            .await
            .unwrap();
            assert_eq!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(
                    a,
                    Resource::new_borrow(rep),
                    K::Ledger
                )
                .await
                .unwrap()
                .unwrap()
                .value,
                bytes
            );
            let reader = <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into(), "root".into(), false)
                .await
                .unwrap();
            assert!(matches!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::save(
                    a,
                    Resource::new_borrow(reader.rep()),
                    K::Control,
                    bytes
                )
                .await,
                Err(E::ReadOnly)
            ));
            rep
        })
        .await?;
    <HostState as HostTransaction>::drop(store.data_mut(), Resource::new_own(rep))?;
    let new_rep = store
        .run_concurrent(async |a| {
            assert!(matches!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(
                    a,
                    Resource::<wit::Transaction>::new_borrow(u32::MAX),
                    K::Control
                )
                .await,
                Err(E::Unauthorized)
            ));
            <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into(), "root".into(), true)
                .await
                .unwrap()
                .rep()
        })
        .await?;
    <HostState as HostTransaction>::drop(store.data_mut(), Resource::new_own(new_rep))?;
    Ok(())
}

#[tokio::test]
async fn cross_workspace_and_cancelled_store_cannot_retain_a_lock() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let backend = Arc::new(NativeSessionBackend::new(native));
    let account_scope = trogonai_harness_wasmtime_host::StoreScope::isolated(
        trogonai_harness_session::layout::WorkspaceRoot::new("/workspace").unwrap(),
    );
    let state = HostState::with_in_memory_stores(HostStores::in_memory().with_sessions(backend.clone()))
        .with_store_scope(account_scope.clone());
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    state.admit_session_configuration(SessionId::new("root")?, control_record().configuration)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into(), "root".into(), true)
                .await
                .unwrap();
        })
        .await?;
    // Abandon the entire component, including a suspended owner's resources.
    drop(store);
    let state = HostState::with_in_memory_stores(HostStores::in_memory().with_sessions(backend.clone()))
        .with_store_scope(account_scope.clone());
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    state.admit_session_configuration(SessionId::new("root")?, control_record().configuration)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into(), "root".into(), true)
                .await
                .unwrap();
        })
        .await?;
    drop(store);
    let scope = trogonai_harness_wasmtime_host::StoreScope::isolated(
        trogonai_harness_session::layout::WorkspaceRoot::new("/other").expect("absolute workspace"),
    );
    let state =
        HostState::with_in_memory_stores(HostStores::in_memory().with_sessions(backend)).with_store_scope(scope);
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    state.admit_session_configuration(SessionId::new("root")?, control_record().configuration)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            assert!(matches!(
                <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into(), "root".into(), true).await,
                Err(E::Unauthorized)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn scoped_locks_preserve_shared_control_exclusion_and_registry_independence() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    state.admit_session_configuration(SessionId::new("root")?, control_record().configuration)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    let (tx_rep, control_rep, ledger_rep) = store
        .run_concurrent(async |a| {
            let tx =
                <HasSelf<HostState> as HostWithStore<HostState>>::open_scope(a, "root".into(), "root".into(), true)
                    .await
                    .unwrap();
            let control = <HasSelf<HostState> as HostTransactionWithStore<HostState>>::acquire_lock(
                a,
                Resource::new_borrow(tx.rep()),
                K::Control,
            )
            .await
            .unwrap();
            assert!(matches!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::acquire_lock(
                    a,
                    Resource::new_borrow(tx.rep()),
                    K::Ledger
                )
                .await,
                Err(E::Busy)
            ));
            let ledger = <HasSelf<HostState> as HostTransactionWithStore<HostState>>::acquire_lock(
                a,
                Resource::new_borrow(tx.rep()),
                K::Managed,
            )
            .await
            .unwrap();
            assert!(matches!(
                <HasSelf<HostState> as HostTransactionWithStore<HostState>>::acquire_lock(
                    a,
                    Resource::new_borrow(tx.rep()),
                    K::Reservation
                )
                .await,
                Err(E::Unauthorized)
            ));
            let record = <HasSelf<HostState> as HostTransactionWithStore<HostState>>::load(
                a,
                Resource::new_borrow(tx.rep()),
                K::Managed,
            )
            .await
            .unwrap()
            .unwrap();
            <HasSelf<HostState> as HostTransactionWithStore<HostState>>::save(
                a,
                Resource::new_borrow(tx.rep()),
                K::Managed,
                record.value,
            )
            .await
            .unwrap();
            (tx.rep(), control.rep(), ledger.rep())
        })
        .await?;
    <HostState as HostScopeLock>::drop(store.data_mut(), Resource::new_own(control_rep))?;
    let next = store
        .run_concurrent(async |a| {
            <HasSelf<HostState> as HostTransactionWithStore<HostState>>::acquire_lock(
                a,
                Resource::new_borrow(tx_rep),
                K::Ledger,
            )
            .await
            .unwrap()
            .rep()
        })
        .await?;
    <HostState as HostScopeLock>::drop(store.data_mut(), Resource::new_own(next))?;
    <HostState as HostScopeLock>::drop(store.data_mut(), Resource::new_own(ledger_rep))?;
    <HostState as HostTransaction>::drop(store.data_mut(), Resource::new_own(tx_rep))?;
    Ok(())
}

#[tokio::test]
async fn in_memory_backend_refuses_scoped_authority() -> anyhow::Result<()> {
    let mut store = wasmtime::Store::new(&engine()?, HostState::with_in_memory_stores(HostStores::in_memory()));
    store
        .run_concurrent(async |a| {
            assert!(matches!(
                <HasSelf<HostState> as HostWithStore<HostState>>::open_scope(a, "root".into(), "root".into(), true)
                    .await,
                Err(E::Unavailable)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn unlocked_scope_and_dropped_lock_cannot_save() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    state.admit_session_configuration(SessionId::new("root")?, control_record().configuration)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            let tx = H::open_scope(a, "root".into(), "root".into(), true).await.unwrap();
            let bytes = trogonai_harness_subagent::communication_store::encode_transport(
                &trogonai_harness_subagent::communication::Ledger::new(SessionId::new("root").unwrap()),
            )
            .unwrap();
            assert!(matches!(
                H::save(a, Resource::new_borrow(tx.rep()), K::Ledger, bytes.clone()).await,
                Err(E::Unauthorized)
            ));
            let guard = H::acquire_lock(a, Resource::new_borrow(tx.rep()), K::Ledger)
                .await
                .unwrap();
            H::load(a, Resource::new_borrow(tx.rep()), K::Ledger).await.unwrap();
            H::save(a, Resource::new_borrow(tx.rep()), K::Ledger, bytes.clone())
                .await
                .unwrap();
            a.with(|mut access| <HostState as HostScopeLock>::drop(access.get(), guard))
                .unwrap();
            assert!(matches!(
                H::save(a, Resource::new_borrow(tx.rep()), K::Ledger, bytes.clone()).await,
                Err(E::Unauthorized)
            ));
            let next = H::acquire_lock(a, Resource::new_borrow(tx.rep()), K::Ledger)
                .await
                .unwrap();
            assert!(
                matches!(
                    H::save(a, Resource::new_borrow(tx.rep()), K::Ledger, bytes.clone()).await,
                    Err(E::Unauthorized)
                ),
                "a lock reacquisition requires a fresh read"
            );
            H::load(a, Resource::new_borrow(tx.rep()), K::Ledger).await.unwrap();
            H::save(a, Resource::new_borrow(tx.rep()), K::Ledger, bytes)
                .await
                .unwrap();
            a.with(|mut access| <HostState as HostScopeLock>::drop(access.get(), next))
                .unwrap();
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn generic_ledger_save_cannot_mint_always_grants() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    state.admit_session_configuration(SessionId::new("root")?, control_record().configuration)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            let tx = H::open(a, "root".into(), "root".into(), true).await.unwrap();
            H::load(a, Resource::new_borrow(tx.rep()), K::Ledger).await.unwrap();
            let mut ledger = trogonai_harness_subagent::communication::Ledger::new(SessionId::new("root").unwrap());
            ledger
                .apply_always_grants(
                    &trogonai_harness_subagent::communication::AdmissionGrants::new(vec![
                        trogonai_harness_contracts::permission::SessionGrant::new("read_file", "*"),
                    ])
                    .unwrap(),
                )
                .unwrap();
            let bytes = trogonai_harness_subagent::communication_store::encode_transport(&ledger).unwrap();
            assert!(matches!(
                H::save(a, Resource::new_borrow(tx.rep()), K::Ledger, bytes).await,
                Err(E::Unauthorized)
            ));
            assert!(
                H::load(a, Resource::new_borrow(tx.rep()), K::Ledger)
                    .await
                    .unwrap()
                    .is_none()
            );
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn approved_always_grants_persist_without_granting_unapproved_patterns() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let root = SessionId::new("root")?;
    let scope = StoreScope::isolated(native.session_store().workspace_root().clone());
    scope.admit_root(root.clone())?;
    let grant = SessionGrant::new("read_file", "allowed/*");
    scope.admit_always_grants(std::slice::from_ref(&grant))?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone()))),
    )
    .with_store_scope(scope);
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            let tx = H::open(a, "root".into(), "root".into(), true).await.unwrap();
            H::load(a, Resource::new_borrow(tx.rep()), K::Ledger).await.unwrap();
            let mut ledger = Ledger::new(root.clone());
            ledger
                .apply_always_grants(&AdmissionGrants::new(vec![grant]).unwrap())
                .unwrap();
            H::save(
                a,
                Resource::new_borrow(tx.rep()),
                K::Ledger,
                trogonai_harness_subagent::communication_store::encode_transport(&ledger).unwrap(),
            )
            .await
            .unwrap();
            let canonical = H::load(a, Resource::new_borrow(tx.rep()), K::Ledger)
                .await
                .unwrap()
                .unwrap();
            let restored =
                trogonai_harness_subagent::communication_store::decode_transport(&canonical.value, &root).unwrap();
            assert_eq!(restored.authority_generation(), 1);
            assert_eq!(restored.authority_grants(), ledger.authority_grants());
            ledger
                .apply_always_grants(&AdmissionGrants::new(vec![SessionGrant::new("read_file", "*")]).unwrap())
                .unwrap();
            assert!(matches!(
                H::save(
                    a,
                    Resource::new_borrow(tx.rep()),
                    K::Ledger,
                    trogonai_harness_subagent::communication_store::encode_transport(&ledger).unwrap()
                )
                .await,
                Err(E::Unauthorized)
            ));
            let canonical = H::load(a, Resource::new_borrow(tx.rep()), K::Ledger)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                canonical.value,
                trogonai_harness_subagent::communication_store::encode_transport(&restored).unwrap()
            );
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn generic_saves_refuse_permission_escalation_and_forged_issuance() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let root = SessionId::new("root")?;
    let mut control = control_record();
    control.configuration.permission_mode = PermissionMode::Ask;
    let mut cap = native.session_store().open_subagent_control_writable(&root).await?;
    trogonai_harness_subagent::control_store::Store::new(&mut cap, root.clone())
        .save(&control)
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(root.clone())?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store.run_concurrent(async |a| {
        type H = HasSelf<HostState>;
        let tx = H::open(a, "root".into(), "root".into(), true).await.unwrap();
        H::load(a, Resource::new_borrow(tx.rep()), K::Control).await.unwrap();
        let unobserved = trogonai_harness_types::BoundOperationId::issued("unobserved", trogonai_harness_types::operation::OperationSource::Model, 1).to_string();
        assert!(matches!(H::prepare_operation(a, Resource::new_borrow(tx.rep()), K::Reservation, unobserved, "forged-child".into(), 1).await, Err(E::Unauthorized)));
        let mut escalated = control.clone();
        escalated.configuration.permission_mode = PermissionMode::Yolo;
        assert!(matches!(H::save(a, Resource::new_borrow(tx.rep()), K::Control, escalated.render().into_bytes()).await, Err(E::Unauthorized)));
        assert_eq!(H::load(a, Resource::new_borrow(tx.rep()), K::Control).await.unwrap().unwrap().value, control.render().into_bytes());
        H::load(a, Resource::new_borrow(tx.rep()), K::Reservation).await.unwrap();
        let mut forged: serde_json::Value = serde_json::from_slice(&create_store::encode_transport(&create_store::Record::new(root.clone()), &root).unwrap()).unwrap();
        forged["generation"] = serde_json::json!(1);
        forged["entries"] = serde_json::json!([{"operation_id":"forged", "request_fingerprint":"0".repeat(64), "child_id":"forged-child"}]);
        let reservation = serde_json::to_vec(&forged).unwrap();
        create_store::decode_transport(&reservation, &root).unwrap();
        assert!(matches!(H::save(a, Resource::new_borrow(tx.rep()), K::Reservation, reservation).await, Err(E::Unauthorized)));
        assert!(H::load(a, Resource::new_borrow(tx.rep()), K::Reservation).await.unwrap().is_none());
        H::load(a, Resource::new_borrow(tx.rep()), K::Ledger).await.unwrap();
        H::save(a, Resource::new_borrow(tx.rep()), K::Ledger, communication_store::encode_transport(&Ledger::new(root.clone())).unwrap()).await.unwrap();
        let scoped = H::open_scope(a, "root".into(), "root".into(), true).await.unwrap();
        let guard = H::acquire_lock(a, Resource::new_borrow(scoped.rep()), K::Managed).await.unwrap();
        H::load(a, Resource::new_borrow(scoped.rep()), K::Managed).await.unwrap();
        let mut registry = child_state::Registry::new("root").unwrap();
        registry.append_one_off("forged-child", child_state::ActiveWork {
            id: "forged-work".into(), request_fingerprint: trogonai_harness_types::ContentHash::of(b"forged"), message: "forged".into(), root_user_intent_context: String::new(), root_user_messages: Vec::new(), root_user_evidence_complete: false, permission_mode: PermissionMode::Yolo, created_at_ms: 1,
        }).unwrap();
        assert!(matches!(H::save(a, Resource::new_borrow(scoped.rep()), K::Managed, child_state::render_registry(&registry).unwrap().into_bytes()).await, Err(E::Unauthorized)));
        let canonical = H::load(a, Resource::new_borrow(scoped.rep()), K::Managed).await.unwrap().unwrap();
        let canonical = child_state::parse_registry(std::str::from_utf8(&canonical.value).unwrap(), "root").unwrap();
        assert!(canonical.children.is_empty());
        a.with(|mut access| <HostState as wit::HostScopeLock>::drop(access.get(), guard)).unwrap();
    }).await?;
    Ok(())
}

#[tokio::test]
async fn persistence_quota_refuses_before_lock_and_returns_capacity_on_drop() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    )
    .with_persistence_resource_limit(1);
    state.admit_session_root(SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            let tx = H::open(a, "root".into(), "root".into(), true).await.unwrap();
            assert!(matches!(
                H::open(a, "root".into(), "root".into(), true).await,
                Err(E::CapacityExceeded)
            ));
            a.with(|mut access| <HostState as HostTransaction>::drop(access.get(), tx))
                .unwrap();
            let next = H::open(a, "root".into(), "root".into(), true).await.unwrap();
            a.with(|mut access| <HostState as HostTransaction>::drop(access.get(), next))
                .unwrap();
        })
        .await?;
    Ok(())
}
