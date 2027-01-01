//! Canonical control records cannot roll back scheduler replay authority.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_permissions::{PermissionRequest, PromptAnswer, PromptResponse, SessionGrant};
use trogonai_harness_subagent::approval_persistence::DurableRegistry;
use trogonai_harness_subagent::approval_registry::{
    ApprovalCommit, ApprovalWaiter, PersistenceError, Registry, ResolveResult, ResponseSubmission, ToolRegistration,
};
use trogonai_harness_subagent::communication::{ApprovalStatus, Ledger};
use trogonai_harness_subagent::execution::work::admit_work;
use trogonai_harness_subagent::scheduler_persistence::SchedulerPersistence;
use trogonai_harness_subagent::work_events::{TransitionInput, append_revision, await_approval};
use trogonai_harness_subagent::{OperationId, QueueStatus, QueuedMessage};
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

#[tokio::test]
async fn native_always_waits_for_the_reviewing_worker_before_granting() -> anyhow::Result<()> {
    review_native_grant(true).await?;
    review_native_grant(false).await
}

async fn review_native_grant(via_client: bool) -> anyhow::Result<()> {
    #[derive(Debug)]
    struct ReviewingWorker {
        pending: Cell<bool>,
    }

    #[async_trait::async_trait(?Send)]
    impl ApprovalWaiter for ReviewingWorker {
        fn grant_review_pending(&self) -> bool {
            self.pending.get()
        }

        async fn submit_response_after_commit(
            &self,
            request_id: u64,
            response: PromptResponse,
            commit: ApprovalCommit<'_>,
        ) -> Result<ResponseSubmission, PersistenceError> {
            assert_eq!(request_id, 7);
            assert_eq!(response.answer(), PromptAnswer::Always);
            assert!(!self.pending.get());
            commit().await?;
            Ok(ResponseSubmission::Accepted)
        }

        fn cancel_approval_turn(&self) {
            panic!("the approval should resolve normally");
        }
    }

    let native = support::native_session_store();
    let (root, root_bytes) = support::durable_session("root", 1);
    let (child, child_bytes) = support::durable_session("child", 1);
    native.commit_encoded(&root_bytes, None).await?;
    native.commit_encoded(&child_bytes, None).await?;
    let sessions = native.session_store();
    let host = native.host();
    let work = OperationId::new("work")?;
    let mut record = control_record();
    record.child_id = child.clone();
    record.parent_id = Some(root.clone());
    record.configuration.permission_mode = PermissionMode::Ask;
    record.queue.push(QueuedMessage::new(
        work.clone(),
        root.clone(),
        "write a note",
        UnixMillis::new(2),
    ));
    append_revision(
        &mut record,
        &[TransitionInput {
            work_item_id: work.clone(),
            previous: None,
            current: QueueStatus::Pending,
            reason: None,
        }],
        UnixMillis::new(2),
    )?;
    admit_work(&mut record, 0, UnixMillis::new(3))?;
    await_approval(&mut record, &work, UnixMillis::new(4))?;
    sessions.lock(&host, &child).await?.control().save(&record).await?;
    sessions
        .lock(&host, &root)
        .await?
        .ledger()
        .save(&Ledger::new(root.clone()))
        .await?;

    let registry = Registry::new(DurableRegistry::new(sessions, &host));
    let worker = Rc::new(ReviewingWorker {
        pending: Cell::new(true),
    });
    let id = OperationId::new("approval")?;
    let grant = SessionGrant::new("write_file", "/workspace/note.txt");
    registry
        .register_tool(
            host.tracer,
            ToolRegistration {
                stable_request_id: id.clone(),
                child_id: child.clone(),
                root_id: root.clone(),
                work_id: work,
                request: &PermissionRequest::new(7, "write a note")?,
                grants: vec![grant.clone()],
                worker: worker.clone(),
                timestamp_ms: UnixMillis::new(5),
            },
        )
        .await?;

    let state = HostState::with_in_memory_stores(
        HostStores::in_memory().with_sessions(Arc::new(NativeSessionBackend::new(native.clone()))),
    );
    state.admit_session_root(root.clone())?;
    let client = state.application_client();
    let offers = client.pending_approvals().await.unwrap();
    assert_eq!(offers.len(), 1);
    let offer = &offers[0];
    assert!(offer.approval().subject.requires_grant_review());
    let stale = state.pending_application_approvals().await.unwrap();
    let answer = if via_client {
        client.answer_approval(offer, PromptAnswer::Always).await
    } else {
        state.answer_application_approval(offer, PromptAnswer::Always).await
    };
    answer.expect("the caller must be able to forward Always for review");
    assert!(
        state
            .answer_application_approval(offer, PromptAnswer::Always)
            .await
            .is_err()
    );
    let before = sessions.read_ledger(&root).await?;
    assert_eq!(before.authority_generation(), 0);
    assert!(before.authority_grants().grants().is_empty());
    assert_eq!(
        sessions.read_ledger(&child).await?.approvals()[0].status(),
        ApprovalStatus::Pending
    );
    assert_eq!(
        sessions.read_control(&child).await?.unwrap().state,
        State::AwaitingApproval
    );

    worker.pending.set(false);
    assert_eq!(
        registry
            .resolve(host.tracer, &id, &child, PromptAnswer::Always, None, UnixMillis::new(6))
            .await?,
        ResolveResult::Accepted
    );
    let after = sessions.read_ledger(&root).await?;
    assert_eq!(after.authority_generation(), 1);
    assert_eq!(after.authority_grants().grants(), &[grant]);
    assert_eq!(
        sessions.read_ledger(&child).await?.approvals()[0].status(),
        ApprovalStatus::AllowedAlways
    );
    assert_eq!(sessions.read_control(&child).await?.unwrap().state, State::Running);
    assert!(client.pending_approvals().await.unwrap().is_empty());
    assert!(client.answer_approval(&stale[0], PromptAnswer::Always).await.is_err());
    Ok(())
}
