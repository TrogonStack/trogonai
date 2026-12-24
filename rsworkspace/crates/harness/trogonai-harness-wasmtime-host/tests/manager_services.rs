//! Generated binding contracts for canonical Manager services.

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

use manager::HostWithStore as M;
use rel::HostWithStore as R;
use trogonai_harness_wasmtime_host::core::trogonstack::trogonai::{
    manager_services as manager, relationship_records as rel,
};
use trogonai_harness_wasmtime_host::{HostState, HostStores, NativeSessionBackend, engine};
use wasmtime::component::HasSelf;
#[tokio::test]
async fn canonical_manager_and_relationship_binding_contract() -> anyhow::Result<()> {
    let native = support::native_session_store();
    for id in ["root", "other", "child"] {
        native.commit_encoded(&support::durable_session(id, 1).1, None).await?;
    }
    let child_id = SessionId::new("child")?;
    let mut capability = native.session_store().open_subagent_control_writable(&child_id).await?;
    let mut record = control_record();
    record.child_id = child_id.clone();
    record.parent_id = Some(SessionId::new("root")?);
    trogonai_harness_subagent::control_store::Store::new(&mut capability, child_id)
        .save(&record)
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone()))),
    );
    state.admit_session_root(trogonai_harness_types::SessionId::new("root")?)?;
    let mut store = wasmtime::Store::new(&engine()?, state);
    store
        .run_concurrent(async |a| {
            let metadata = <HasSelf<HostState> as M<HostState>>::bootstrap(a, "root".into(), "root".into())
                .await
                .unwrap();
            assert!(!metadata.model.is_empty());
            assert!(
                <HasSelf<HostState> as M<HostState>>::bootstrap(a, "root".into(), "other".into())
                    .await
                    .is_err()
            );
            assert!(
                <HasSelf<HostState> as M<HostState>>::history(a, "root".into(), "../root".into(), None, 1)
                    .await
                    .is_err()
            );
            let page = <HasSelf<HostState> as M<HostState>>::history(a, "root".into(), "root".into(), None, 1)
                .await
                .unwrap();
            assert_eq!(page.session_id, "root");
            <HasSelf<HostState> as M<HostState>>::invalidate(a, "root".into())
                .await
                .unwrap();
            assert!(
                <HasSelf<HostState> as R<HostState>>::ensure_child(a, "root".into(), "root".into(), "other".into())
                    .await
                    .is_err()
            );
            assert!(
                <HasSelf<HostState> as R<HostState>>::state(a, "root".into(), "../root".into())
                    .await
                    .is_err()
            );
            let edge =
                <HasSelf<HostState> as R<HostState>>::ensure_child(a, "root".into(), "root".into(), "child".into())
                    .await
                    .unwrap();
            let page = <HasSelf<HostState> as R<HostState>>::page(a, "root".into(), "root".into(), None, 1, 1)
                .await
                .unwrap();
            assert_eq!(page.candidates.len(), 1);
            assert_eq!(page.candidates[0].slot, edge.slot);
            let state = <HasSelf<HostState> as R<HostState>>::state(a, "root".into(), "root".into())
                .await
                .unwrap();
            assert_eq!(state.generation, page.generation);
            let lookup =
                <HasSelf<HostState> as R<HostState>>::lookup_slot(a, "root".into(), "root".into(), "child".into())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(lookup.slot, edge.slot);
            let candidate = <HasSelf<HostState> as R<HostState>>::candidate_at(
                a,
                "root".into(),
                "root".into(),
                state.generation,
                edge.slot,
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(candidate.child_id, "child");
            <HasSelf<HostState> as R<HostState>>::recover_for_query(a, "root".into(), "root".into())
                .await
                .unwrap();
            let delivery = <HasSelf<HostState> as R<HostState>>::delivery_page(a, "root".into(), "root".into(), 1, 1)
                .await
                .unwrap();
            <HasSelf<HostState> as R<HostState>>::advance_delivery(
                a,
                "root".into(),
                "root".into(),
                delivery.start_offset,
                delivery.next_offset,
            )
            .await
            .unwrap();
            assert!(matches!(
                <HasSelf<HostState> as R<HostState>>::page(a, "root".into(), "root".into(), None, 0, 1).await,
                Err(rel::IndexError::InvalidCursor)
            ));
            let generation = <HasSelf<HostState> as R<HostState>>::bump_generation(a, "root".into(), "root".into())
                .await
                .unwrap();
            assert!(generation > page.generation);
            assert!(matches!(
                <HasSelf<HostState> as R<HostState>>::page(
                    a,
                    "root".into(),
                    "root".into(),
                    Some(rel::Cursor {
                        generation: page.generation,
                        offset: 0
                    }),
                    1,
                    1
                )
                .await,
                Err(rel::IndexError::StaleCursor)
            ));
            assert!(
                <HasSelf<HostState> as R<HostState>>::remove_child(a, "root".into(), "root".into(), "child".into())
                    .await
                    .unwrap()
            );
        })
        .await?;
    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native))),
    );
    state.admit_session_root(SessionId::new("root")?)?;
    let mut reopened = wasmtime::Store::new(&engine()?, state);
    reopened
        .run_concurrent(async |a| {
            let page = <HasSelf<HostState> as rel::HostWithStore<HostState>>::page(
                a,
                "root".into(),
                "root".into(),
                None,
                1,
                1,
            )
            .await
            .unwrap();
            assert!(page.candidates.is_empty());
        })
        .await?;
    Ok(())
}
