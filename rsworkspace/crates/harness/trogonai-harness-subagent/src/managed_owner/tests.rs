mod hardness_lifecycle_tests;

use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::Mode as FileMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::{PermissionRequest, PromptAnswer, PromptResponse};
use trogonai_harness_session::child_store::Mode as HoldMode;
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::UnixMillis;

use super::*;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::hash::ContentHash;

use crate::admission::AdmissionSnapshot;
use crate::approval_registry::{
    ApprovalPersistence, ApprovalWaiter, PersistedApproval, PersistenceError, Registry, ResponseSubmission,
    ToolRegistration,
};
use crate::child_state::{ActiveWork, DelegatedQueuedMessage, Registry as ChildRegistry, WorkOutcome};
use crate::communication::{ApprovalResponse, IdentityFingerprint, Invalidation};
use crate::execution::preferences::TurnPreferences;
use crate::execution::recovery::RunOutcome;
use crate::execution::services::ServiceError;
use crate::name::OperationId;

const PARENT: &str = "01J00000000000000000000000";
const CHILD: &str = "01J00000000000000000000001";
const SESSION_PATH: &str = "sessions/01J00000000000000000000000";

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("a session id")
}

fn held() -> SessionChildCapability {
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    block_on(SessionChildCapability::init_subagent_control(
        root as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .expect("a session directory trogonai may hold")
}

fn active(id: &str) -> ActiveWork {
    ActiveWork {
        id: id.to_owned(),
        request_fingerprint: ContentHash::from_bytes([0; 32]),
        message: "review".to_owned(),
        root_user_intent_context: String::new(),
        root_user_messages: Vec::new(),
        root_user_evidence_complete: false,
        permission_mode: PermissionMode::Yolo,
        created_at_ms: 1,
    }
}

fn host() -> (FixedClock, FixedTimer, CancelToken) {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    (clock, timer, CancelToken::new())
}

#[test]
fn recover_interrupted_clears_running_children_on_disk() {
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let (clock, timer, cancel) = host();
    let mut registry = ChildRegistry::new(PARENT).expect("registry");
    registry
        .append_persistent(CHILD, "reviewer", "", active("r-work"))
        .expect("append");
    block_on(store.save(&registry)).expect("save");
    block_on(recover_interrupted(&mut store, &clock, &timer, &cancel)).expect("recover");
    let restored = block_on(store.load()).expect("load");
    assert_eq!(restored.children[0].phase, Phase::Interrupted);
    assert!(restored.children[0].active.is_none());
    assert_eq!(restored.children[0].last_outcome, Some(WorkOutcome::Interrupted));
}

#[test]
fn observe_reads_phase_and_outcome_from_durable_state() {
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let (clock, timer, cancel) = host();
    let mut registry = ChildRegistry::new(PARENT).expect("registry");
    registry.append_one_off(CHILD, active("r-work")).expect("append");
    registry
        .finish(CHILD, "r-work", WorkOutcome::Completed, None)
        .expect("finish");
    block_on(store.save(&registry)).expect("save");
    let seen = block_on(observe(&mut store, &session(CHILD), &clock, &timer, &cancel)).expect("observe");
    assert_eq!(seen.phase, Phase::Finished);
    assert_eq!(seen.outcome, Some(WorkOutcome::Completed));
}

#[test]
fn phase_transition_updates_running_work() {
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let (clock, timer, cancel) = host();
    let mut registry = ChildRegistry::new(PARENT).expect("registry");
    registry
        .append_persistent(CHILD, "reviewer", "", active("r-work"))
        .expect("append");
    block_on(store.save(&registry)).expect("save");
    block_on(phase_transition(
        &mut store,
        &session(CHILD),
        "r-work",
        Phase::AwaitingApproval,
        &clock,
        &timer,
        &cancel,
    ))
    .expect("transition");
    let restored = block_on(store.load()).expect("load");
    assert_eq!(restored.children[0].phase, Phase::AwaitingApproval);
}

#[derive(Debug, Default)]
struct FakePersistence;

#[async_trait(?Send)]
impl ApprovalPersistence for FakePersistence {
    async fn register(&self, _: PersistedApproval<'_>) -> Result<(), PersistenceError> {
        Ok(())
    }

    async fn commit_response(&self, _: &ApprovalResponse, _: IdentityFingerprint) -> Result<(), PersistenceError> {
        Ok(())
    }

    async fn invalidate(
        &self,
        _: &OperationId,
        _: &SessionId,
        _: Invalidation,
        _: UnixMillis,
    ) -> Result<(), PersistenceError> {
        Ok(())
    }
}

#[derive(Debug)]
struct FakeWorker {
    request_id: u64,
    response: std::sync::Mutex<Option<PromptResponse>>,
}

#[async_trait(?Send)]
impl ApprovalWaiter for FakeWorker {
    async fn submit_response_after_commit(
        &self,
        expected_request_id: u64,
        response: PromptResponse,
        commit: crate::approval_registry::ApprovalCommit<'_>,
    ) -> Result<ResponseSubmission, PersistenceError> {
        if self.response.lock().expect("lock").is_some() {
            return Ok(ResponseSubmission::NoPending);
        }
        if self.request_id != expected_request_id {
            return Ok(ResponseSubmission::Stale);
        }
        commit().await?;
        *self.response.lock().expect("lock") = Some(response);
        Ok(ResponseSubmission::Accepted)
    }

    fn cancel_approval_turn(&self) {
        let mut held = self.response.lock().expect("lock");
        if held.is_some() {
            return;
        }
        *held = Some(PromptResponse::new(PromptAnswer::Deny, None));
    }
}

#[derive(Debug, Default)]
struct FakeSteering {
    queued: std::sync::Mutex<Vec<(String, SteeringReceipt)>>,
}

impl ActiveSteering for FakeSteering {
    fn admit_active_steering(&self, text: &str, receipt: SteeringReceipt) -> bool {
        self.queued.lock().expect("lock").push((text.to_owned(), receipt));
        true
    }
}

#[test]
fn child_feedback_deduplicates_operations_bounds_receipts_and_reports_delivery() {
    let mut capability = held();
    block_on(async {
        let mut store = Store::new(&mut capability, session(PARENT));
        let (clock, timer, cancel) = host();
        let owner = Owner::new(Registry::new(FakePersistence));
        owner.start(session(CHILD)).await.expect("started");
        let steering = Rc::new(FakeSteering::default());
        {
            let slots = owner.slots();
            let mut guard = slots.lock().expect("lock");
            let slot = guard.slots.first_mut().expect("slot");
            slot.active_steering = Some(steering.clone());
            slot.work_id = Some("r-work".to_owned());
        }
        let fingerprint = ContentHash::from_bytes([1; 32]);

        assert_eq!(
            owner
                .steer(
                    &mut store,
                    &session(CHILD),
                    "previous-work",
                    "first",
                    fingerprint,
                    "same text",
                    &clock,
                    &timer,
                    &cancel,
                )
                .await,
            FeedbackResult::Waiting
        );
        assert!(owner.feedback_replay("first", fingerprint).is_none());
        assert_eq!(
            owner
                .steer(
                    &mut store,
                    &session(CHILD),
                    "r-work",
                    "first",
                    fingerprint,
                    "same text",
                    &clock,
                    &timer,
                    &cancel,
                )
                .await,
            FeedbackResult::Receipt(trogonai_harness_tooling::subagent_label::SteeringDelivery::Queued)
        );
        assert_eq!(
            owner
                .steer(
                    &mut store,
                    &session(CHILD),
                    "r-work",
                    "first",
                    fingerprint,
                    "same text",
                    &clock,
                    &timer,
                    &cancel,
                )
                .await,
            FeedbackResult::Receipt(trogonai_harness_tooling::subagent_label::SteeringDelivery::Queued)
        );
        assert_eq!(
            owner
                .steer(
                    &mut store,
                    &session(CHILD),
                    "r-work",
                    "first",
                    ContentHash::from_bytes([2; 32]),
                    "different",
                    &clock,
                    &timer,
                    &cancel,
                )
                .await,
            FeedbackResult::Conflict
        );
        for index in 1..MAX_FEEDBACK_ITEMS {
            assert_eq!(
                owner
                    .steer(
                        &mut store,
                        &session(CHILD),
                        "r-work",
                        &format!("feedback-{index}"),
                        fingerprint,
                        "same text",
                        &clock,
                        &timer,
                        &cancel,
                    )
                    .await,
                FeedbackResult::Receipt(trogonai_harness_tooling::subagent_label::SteeringDelivery::Queued)
            );
        }
        assert_eq!(
            owner
                .steer(
                    &mut store,
                    &session(CHILD),
                    "r-work",
                    "overflow",
                    fingerprint,
                    "same text",
                    &clock,
                    &timer,
                    &cancel,
                )
                .await,
            FeedbackResult::Capacity
        );

        let queued = steering.queued.lock().expect("lock");
        assert_eq!(queued.len(), MAX_FEEDBACK_ITEMS);
        for (_, receipt) in queued.iter() {
            receipt.store(trogonai_harness_tooling::subagent_label::SteeringDelivery::Applied);
        }
        drop(queued);
        assert_eq!(
            owner.feedback_replay("first", fingerprint),
            Some(FeedbackResult::Receipt(
                trogonai_harness_tooling::subagent_label::SteeringDelivery::Applied
            ))
        );
        assert_eq!(owner.feedback_updates().len(), MAX_FEEDBACK_ITEMS);
        owner.acknowledge_feedback(
            &session("01J00000000000000000000002"),
            "first",
            trogonai_harness_tooling::subagent_label::SteeringDelivery::Applied,
        );
        assert_eq!(owner.feedback_updates().len(), MAX_FEEDBACK_ITEMS);
        owner.acknowledge_feedback(
            &session(CHILD),
            "first",
            trogonai_harness_tooling::subagent_label::SteeringDelivery::Applied,
        );
        assert_eq!(owner.feedback_updates().len(), MAX_FEEDBACK_ITEMS - 1);
    });
}

struct SleepingTimer;

#[async_trait]
impl trogonai_harness_host::Timer for SleepingTimer {
    async fn sleep(&self, _duration: std::time::Duration) {
        std::future::pending::<()>().await;
    }
}

#[test]
fn a_restart_parks_until_a_dropped_waiter_lets_the_finished_slot_go() {
    let owner = Owner::new(Registry::new(FakePersistence));
    block_on(owner.start(session(CHILD))).expect("a slot starts");
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let (clock, _, cancel) = host();
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let child = session(CHILD);
    let mut waiting = Box::pin(owner.wait(
        &mut store,
        &child,
        std::time::Duration::from_secs(3600),
        &clock,
        &SleepingTimer,
        &cancel,
    ));
    assert!(waiting.as_mut().poll(&mut context).is_pending());
    owner
        .slots()
        .lock()
        .expect("lock")
        .slots
        .first_mut()
        .expect("slot")
        .completion = SlotCompletion::Unpublished;

    let mut restart = std::pin::pin!(owner.start(session(CHILD)));
    assert!(
        restart.as_mut().poll(&mut context).is_pending(),
        "a finished slot with a waiter is not replaced under it"
    );

    drop(waiting);

    assert_eq!(
        restart.as_mut().poll(&mut context),
        std::task::Poll::Ready(Ok(StartResult::Started)),
        "dropping the waiter's future releases its hold on the slot"
    );
    let slots = owner.slots();
    let guard = slots.lock().expect("lock");
    assert_eq!(guard.slots.len(), 1);
    assert_eq!(guard.slots[0].completion, SlotCompletion::Running);
    assert_eq!(guard.slots[0].waiters, 0);
}

#[test]
fn detaching_a_worker_waits_for_its_pin_without_holding_the_owner_lock() {
    let tracer = Tracer::disabled();
    let owner = Owner::new(Registry::new(FakePersistence));
    block_on(owner.start(session(CHILD))).expect("a slot starts");
    let slots = owner.slots();
    let worker = Rc::new(FakeWorker {
        request_id: 9,
        response: std::sync::Mutex::new(None),
    });
    {
        let mut guard = slots.lock().expect("lock");
        let slot = guard.slots.first_mut().expect("slot");
        slot.worker = Some(worker);
        assert!(slot.route.pin(true));
    }
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let child = session(CHILD);
    let mut detaching = std::pin::pin!(detach_worker(
        owner.approvals(),
        &tracer,
        &slots,
        &child,
        UnixMillis::new(2),
    ));

    assert!(detaching.as_mut().poll(&mut context).is_pending());
    {
        let mut guard = slots.try_lock().expect("a pending detach leaves the owner lock free");
        let slot = guard.slots.first_mut().expect("slot");
        assert!(slot.worker.is_some(), "the pinned route stays attached");
        slot.route.release();
    }

    assert!(detaching.as_mut().poll(&mut context).is_ready());
    assert!(slots.lock().expect("lock").slots[0].worker.is_none());
}

#[test]
fn failure_to_publish_completion_returns_state_unavailable_instead_of_waiting() {
    let owner = Owner::new(Registry::new(FakePersistence));
    block_on(owner.start(session(CHILD))).expect("a slot starts");
    {
        let slots = owner.slots();
        let mut guard = slots.lock().expect("lock");
        let slot = guard.slots.first_mut().expect("slot");
        slot.completion = SlotCompletion::Unpublished;
        slot.done.signal();
    }
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let (clock, timer, cancel) = host();
    let result = block_on(owner.wait(
        &mut store,
        &session(CHILD),
        std::time::Duration::from_millis(1),
        &clock,
        &timer,
        &cancel,
    ));
    assert_eq!(result, Err(WaitError::StateUnavailable));
    assert!(owner.slots().lock().expect("lock").slots.is_empty());
}

#[test]
fn worker_detach_invalidates_approval_routes_before_worker_deinit() {
    block_on(async {
        let tracer = Tracer::disabled();
        let owner = Owner::new(Registry::new(FakePersistence));
        owner.start(session(CHILD)).await.expect("a slot starts");
        let worker = Rc::new(FakeWorker {
            request_id: 9,
            response: std::sync::Mutex::new(None),
        });
        let slots = owner.slots();
        {
            let mut guard = slots.lock().expect("lock");
            let slot = guard.slots.first_mut().expect("slot");
            slot.worker = Some(worker.clone());
        }
        let request = PermissionRequest::new(9, "review").expect("a permission request");
        let route = super::run::attach_route_waiter(&slots, &session(CHILD));
        owner
            .approvals()
            .register_tool(
                &tracer,
                ToolRegistration {
                    stable_request_id: OperationId::new("approval").expect("id"),
                    child_id: session(CHILD),
                    root_id: session(PARENT),
                    work_id: OperationId::new("work").expect("id"),
                    request: &request,
                    grants: Vec::new(),
                    worker: route,
                    timestamp_ms: UnixMillis::new(1),
                },
            )
            .await
            .expect("registered");

        detach_worker(owner.approvals(), &tracer, &slots, &session(CHILD), UnixMillis::new(2)).await;

        assert!(slots.lock().expect("lock").slots[0].worker.is_none());
        assert!(owner.approvals().pending_routes(0, 8).routes.is_empty());
        let route = super::run::attach_route_waiter(&slots, &session(CHILD));
        let commit = || {
            Box::pin(async { Ok(()) })
                as std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), PersistenceError>>>>
        };
        let submission = route
            .submit_response_after_commit(9, PromptResponse::new(PromptAnswer::Deny, None), &commit)
            .await
            .expect("submitted");
        assert_eq!(submission, ResponseSubmission::NoPending);
    });
}

#[derive(Debug)]
struct Harness;

#[async_trait(?Send)]
impl ManagedTurnServices for Harness {
    async fn capture(&self, _: ManagedCaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        Err(ServiceError::AdmissionFailed)
    }

    async fn run(
        &self,
        _: &mut ManagedTurnContext,
        _: DelegatedQueuedMessage,
        _: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        Ok(RunOutcome::Completed)
    }
}

#[test]
fn cancellation_join_wakes_a_blocked_permission_with_deny() {
    block_on(async {
        let owner = Owner::new(Registry::new(FakePersistence));
        owner.start(session(CHILD)).await.expect("started");
        let worker = Rc::new(FakeWorker {
            request_id: 9,
            response: std::sync::Mutex::new(None),
        });
        let slots = owner.slots();
        {
            let mut guard = slots.lock().expect("lock");
            let slot = guard.slots.first_mut().expect("slot");
            slot.worker = Some(worker.clone());
        }
        owner.cancel(&session(CHILD)).expect("cancelled");
        assert!(
            slots
                .lock()
                .expect("lock")
                .slots
                .first()
                .expect("slot")
                .cancel
                .is_cancelled()
        );
        worker.cancel_approval_turn();
        assert_eq!(
            worker
                .response
                .lock()
                .expect("lock")
                .as_ref()
                .map(|response| response.answer()),
            Some(PromptAnswer::Deny)
        );
    });
}

#[test]
fn cancel_and_join_clears_a_running_slot_after_publication() {
    let mut capability = held();
    block_on(async {
        let mut store = Store::new(&mut capability, session(PARENT));
        let mut registry = ChildRegistry::new(PARENT).expect("registry");
        registry.append_one_off(CHILD, active("r-work")).expect("append");
        store.save(&registry).await.expect("save");
        let (clock, timer, cancel) = host();
        let owner = Owner::new(Registry::new(FakePersistence));
        owner.start(session(CHILD)).await.expect("started");
        owner
            .complete_slot(
                &mut store,
                &session(CHILD),
                super::run::OneOutcome {
                    work_id: "r-work".to_owned(),
                    outcome: WorkOutcome::Cancelled,
                    failure: None,
                },
                &clock,
                &timer,
                &CancelToken::new(),
            )
            .await;
        owner
            .cancel_and_join(&mut store, &session(CHILD), &clock, &timer, &cancel)
            .await;
        assert!(owner.slots().lock().expect("lock").slots.is_empty());
        let seen = observe(&mut store, &session(CHILD), &clock, &timer, &cancel)
            .await
            .expect("observe");
        assert_eq!(seen.outcome, Some(WorkOutcome::Cancelled));
    });
}

#[test]
fn run_one_maps_admission_failure_to_a_failed_outcome() {
    let mut capability = held();
    block_on(async {
        let tracer = Tracer::disabled();
        let owner = Owner::new(Registry::new(FakePersistence));
        owner.start(session(CHILD)).await.expect("started");
        let mut store = Store::new(&mut capability, session(PARENT));
        let mut registry = ChildRegistry::new(PARENT).expect("registry");
        registry.append_one_off(CHILD, active("r-work")).expect("append");
        store.save(&registry).await.expect("save");
        let (clock, timer, cancel) = host();
        let slots = owner.slots();
        let outcome = run_one(
            &owner,
            &slots,
            &session(CHILD),
            &mut store,
            &Harness,
            TurnPreferences {
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: trogonai_harness_types::ModelId::new("test").expect("model"),
                effort: ReasoningEffort::Auto,
            },
            &tracer,
            UnixMillis::new(1),
            &clock,
            &timer,
            &cancel,
        )
        .await;
        assert_eq!(outcome.outcome, WorkOutcome::Failed);
        assert!(outcome.failure.is_some());
    });
}
