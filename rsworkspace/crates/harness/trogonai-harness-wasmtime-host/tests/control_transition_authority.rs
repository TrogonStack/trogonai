//! Canonical control records cannot roll back scheduler replay authority.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;
use std::sync::Arc;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_subagent::{
    configuration::Configuration,
    control_store::Record,
    lifecycle::{Mode, State},
    name::SubagentName,
    notification::{NotificationPolicy, NotificationPolicyInput, StopCondition},
};
use trogonai_harness_types::{SessionId, UnixMillis, config::EffortName};
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::scheduler_transactions::{
    self as wit, HostTransactionWithStore, HostWithStore, RecordKind as K, TransactionError as E,
};
use trogonai_harness_wasmtime_host::{HostState, HostStores, NativeSessionBackend, engine};
use wasmtime::component::{HasSelf, Resource};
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
async fn fresh_transaction_cannot_roll_back_canonical_control_replay_floors() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let root = SessionId::new("root")?;
    let old = control_record();
    let mut current = old.clone();
    current.legacy_replay_closed = true;
    current.model_epoch_high = 4;
    current.model_replay_floor = 3;
    let mut capability = native.session_store().open_subagent_control_writable(&root).await?;
    trogonai_harness_subagent::control_store::Store::new(&mut capability, root.clone())
        .save(&current)
        .await?;
    drop(capability);
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone()))),
    );
    state.admit_session_root(root.clone())?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |accessor| {
            type H = HasSelf<HostState>;
            let transaction = H::open(accessor, "root".into(), "root".into(), true).await.unwrap();
            let rep = transaction.rep();
            let observed = H::load(accessor, Resource::new_borrow(rep), K::Control)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(observed.value, current.render().as_bytes());
            assert!(
                matches!(
                    H::save(
                        accessor,
                        Resource::new_borrow(rep),
                        K::Control,
                        old.render().into_bytes()
                    )
                    .await,
                    Err(E::Unauthorized)
                ),
                "fresh observed-byte CAS does not authorize a historical replay floor"
            );
            accessor
                .with(|mut access| wit::HostTransaction::drop(access.get(), transaction))
                .unwrap();
        })
        .await?;
    let mut capability = native.session_store().open_subagent_control_read_only(&root).await?;
    let after = trogonai_harness_subagent::control_store::Store::new(&mut capability, root)
        .load_optional()
        .await?
        .unwrap();
    assert_eq!(after, current);
    Ok(())
}

#[tokio::test]
async fn a_guest_cannot_write_a_read_only_child_back_to_full_access() -> anyhow::Result<()> {
    let native = support::native_session_store();
    native
        .commit_encoded(&support::durable_session("root", 1).1, None)
        .await?;
    let root = SessionId::new("root")?;
    let mut current = control_record();
    current.configuration.access = trogonai_harness_subagent::ChildAccess::ReadOnly;
    let mut capability = native.session_store().open_subagent_control_writable(&root).await?;
    trogonai_harness_subagent::control_store::Store::new(&mut capability, root.clone())
        .save(&current)
        .await?;
    drop(capability);
    let mut widened = current.clone();
    widened.configuration.access = trogonai_harness_subagent::ChildAccess::Full;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone()))),
    );
    state.admit_session_root(root.clone())?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |accessor| {
            type H = HasSelf<HostState>;
            let transaction = H::open(accessor, "root".into(), "root".into(), true).await.unwrap();
            let rep = transaction.rep();
            H::load(accessor, Resource::new_borrow(rep), K::Control)
                .await
                .unwrap()
                .unwrap();
            assert!(
                matches!(
                    H::save(
                        accessor,
                        Resource::new_borrow(rep),
                        K::Control,
                        widened.render().into_bytes()
                    )
                    .await,
                    Err(E::Unauthorized)
                ),
                "no configure the host admitted names an access, so none can widen one"
            );
            accessor
                .with(|mut access| wit::HostTransaction::drop(access.get(), transaction))
                .unwrap();
        })
        .await?;
    let mut capability = native.session_store().open_subagent_control_read_only(&root).await?;
    let after = trogonai_harness_subagent::control_store::Store::new(&mut capability, root)
        .load_optional()
        .await?
        .unwrap();
    assert_eq!(
        after.configuration.access,
        trogonai_harness_subagent::ChildAccess::ReadOnly
    );
    Ok(())
}
