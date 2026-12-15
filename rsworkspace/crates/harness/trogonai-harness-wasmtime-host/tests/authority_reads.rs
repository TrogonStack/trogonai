//! Canonical authority reads through generated host resource bindings.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;
use std::sync::Arc;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::authority_reads::{
    self as wit, HostAuthorityReader, HostAuthorityReaderWithStore, HostWithStore, ReadError,
};
use trogonai_harness_wasmtime_host::{HostState, HostStores, NativeSessionBackend, engine};
use wasmtime::component::{HasSelf, Resource};

#[tokio::test]
async fn canonical_reads_drop_and_refuse_unissued_handles() -> anyhow::Result<()> {
    let native = support::native_session_store();
    for id in ["root", "other"] {
        native.commit_encoded(&support::durable_session(id, 1).1, None).await?;
    }
    let id = trogonai_harness_types::SessionId::new("root")?;
    let ledger = trogonai_harness_subagent::communication::Ledger::new(id.clone());
    let mut cap = native.session_store().open_subagent_control_writable(&id).await?;
    trogonai_harness_subagent::communication_store::Store::new(&mut cap, id)
        .save(&ledger)
        .await?;
    let control = control_record();
    trogonai_harness_subagent::control_store::Store::new(&mut cap, control.child_id.clone())
        .save(&control)
        .await?;
    drop(cap);
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    let rep = store
        .run_concurrent(async |accessor| {
            let reader = <HasSelf<HostState> as HostWithStore<HostState>>::open(accessor, "root".into())
                .await
                .unwrap();
            let rep = reader.rep();
            assert!(
                <HasSelf<HostState> as HostAuthorityReaderWithStore<HostState>>::control(
                    accessor,
                    Resource::new_borrow(rep),
                    "root".into()
                )
                .await
                .unwrap()
                .is_some()
            );
            let record = <HasSelf<HostState> as HostAuthorityReaderWithStore<HostState>>::authority(
                accessor,
                Resource::new_borrow(rep),
                "root".into(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(record.session_id, "root");
            assert!(!record.value.is_empty());
            for id in ["other", "missing", "../root"] {
                assert!(matches!(
                    <HasSelf<HostState> as HostAuthorityReaderWithStore<HostState>>::authority(
                        accessor,
                        Resource::new_borrow(rep),
                        id.into()
                    )
                    .await,
                    Err(ReadError::Unauthorized)
                ));
            }
            for parent in ["missing", "../root"] {
                assert!(matches!(
                    <HasSelf<HostState> as HostWithStore<HostState>>::open(accessor, parent.into()).await,
                    Err(ReadError::Unauthorized)
                ));
            }
            rep
        })
        .await?;
    <HostState as HostAuthorityReader>::drop(store.data_mut(), Resource::new_own(rep))?;
    store
        .run_concurrent(async |accessor| {
            for rep in [rep, u32::MAX] {
                assert!(matches!(
                    <HasSelf<HostState> as HostAuthorityReaderWithStore<HostState>>::authority(
                        accessor,
                        Resource::<wit::AuthorityReader>::new_borrow(rep),
                        "root".into()
                    )
                    .await,
                    Err(ReadError::Unauthorized)
                ));
            }
        })
        .await?;
    Ok(())
}

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_session::child_store::{ManagedChildKind, ManagedName};
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_subagent::{
    configuration::Configuration,
    control_store::Record,
    lifecycle::{Mode, State},
    name::SubagentName,
    notification::{NotificationPolicy, NotificationPolicyInput, StopCondition},
};
use trogonai_harness_types::SessionId;
use trogonai_harness_types::{UnixMillis, config::EffortName};
use trogonai_harness_wasmtime_host::StoreScope;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::session_store;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    manager_services as manager, relationship_records as relationships, scheduler_transactions as scheduler,
    session_writers as writers,
};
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
async fn an_unavailable_factory_never_issues_a_reader() -> anyhow::Result<()> {
    let state = HostState::with_in_memory_stores(HostStores::in_memory());
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                <HasSelf<HostState> as HostWithStore<HostState>>::open(accessor, "root".into()).await,
                Err(ReadError::Unavailable)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn issuance_refuses_a_parent_from_another_workspace() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let scope = trogonai_harness_wasmtime_host::StoreScope::isolated(
        trogonai_harness_session::layout::WorkspaceRoot::new("/other").expect("absolute workspace"),
    );
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    )
    .with_store_scope(scope);
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |accessor| {
            assert!(matches!(
                <HasSelf<HostState> as HostWithStore<HostState>>::open(accessor, "root".into()).await,
                Err(ReadError::Unauthorized)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn malformed_durable_authority_is_an_error_not_an_absent_record() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let id = SessionId::new("root")?;
    let mut cap = native.session_store().open_subagent_control_writable(&id).await?;
    cap.atomic_replace(
        ManagedChildKind::SubagentControl,
        &ManagedName::new("communication.json")?,
        b"{}",
    )
    .await?;
    drop(cap);
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |accessor| {
            let resource = <HasSelf<HostState> as HostWithStore<HostState>>::open(accessor, "root".into())
                .await
                .unwrap();
            assert!(matches!(
                <HasSelf<HostState> as HostAuthorityReaderWithStore<HostState>>::authority(
                    accessor,
                    resource,
                    "root".into()
                )
                .await,
                Err(ReadError::InvalidRecord)
            ));
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn host_admitted_root_refuses_guest_selected_root_and_other_account() -> anyhow::Result<()> {
    let native = support::native_session_store();
    for id in ["root", "other"] {
        native.commit_encoded(&support::durable_session(id, 1).1, None).await?;
    }
    let backend = Arc::new(NativeSessionBackend::new(native));
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    scope.admit_root(SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(
        &engine()?,
        HostState::with_in_memory_stores(HostStores::in_memory().with_sessions(backend.clone()))
            .with_store_scope(scope),
    );
    store
        .run_concurrent(async |a| {
            type H = HasSelf<HostState>;
            let reader = H::open(a, "root".into()).await.unwrap();
            assert!(matches!(H::open(a, "other".into()).await, Err(ReadError::Unauthorized)));
            assert!(matches!(
                H::authority(a, Resource::new_borrow(reader.rep()), "other".into()).await,
                Err(ReadError::Unauthorized)
            ));
            assert!(
                <H as session_store::HostWithStore<HostState>>::load(a, "other".into())
                    .await
                    .is_err()
            );
            assert!(
                <H as session_store::HostWithStore<HostState>>::remove(a, "other".into())
                    .await
                    .is_err()
            );
            assert!(matches!(
                <H as scheduler::HostWithStore<HostState>>::open(a, "other".into(), "other".into(), true).await,
                Err(scheduler::TransactionError::Unauthorized)
            ));
            assert!(
                <H as writers::HostWithStore<HostState>>::open(a, "other".into(), "other".into())
                    .await
                    .is_err()
            );
            assert!(
                <H as writers::HostWithStore<HostState>>::start(a, "other".into(), "new-child".into(), None, None)
                    .await
                    .is_err()
            );
            assert!(
                <H as manager::HostWithStore<HostState>>::bootstrap(a, "other".into(), "other".into())
                    .await
                    .is_err()
            );
            assert!(
                <H as relationships::HostWithStore<HostState>>::ensure_child(
                    a,
                    "other".into(),
                    "other".into(),
                    "root".into()
                )
                .await
                .is_err()
            );
        })
        .await?;
    let other_account = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    other_account.admit_root(SessionId::new("root")?)?;
    let mut other = wasmtime::Store::new(
        &engine()?,
        HostState::with_in_memory_stores(HostStores::in_memory().with_sessions(backend))
            .with_store_scope(other_account),
    );
    other
        .run_concurrent(async |a| {
            assert!(matches!(
                <HasSelf<HostState> as HostWithStore<HostState>>::open(a, "root".into()).await,
                Err(ReadError::Unauthorized)
            ));
        })
        .await?;
    Ok(())
}
