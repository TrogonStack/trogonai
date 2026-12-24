#![allow(clippy::unwrap_used)]
//! Managed completion and feedback do not hold one lock while waiting for another.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::PrivateDirHandle;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{CancelToken, Mode as FileMode, Timer};
use trogonai_harness_session::child_store::{Mode as HoldMode, SessionChildCapability};
use trogonai_harness_subagent::approval_registry::{
    ApprovalPersistence, PersistedApproval, PersistenceError, Registry,
};
use trogonai_harness_subagent::child_state::{ActiveWork, Phase, Registry as ChildRegistry, Store, WorkOutcome};
use trogonai_harness_subagent::communication::{ApprovalResponse, IdentityFingerprint, Invalidation};
use trogonai_harness_subagent::managed_owner::{FeedbackResult, OneOutcome, Owner, StartResult};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::{SessionId, UnixMillis};

#[derive(Debug)]
struct NoApprovals;

#[async_trait(?Send)]
impl ApprovalPersistence for NoApprovals {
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

#[derive(Default)]
struct LockGate(AtomicBool);

#[async_trait]
impl Timer for LockGate {
    async fn sleep(&self, _: Duration) {
        std::future::poll_fn(|_| {
            if self.0.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
        .await;
    }
}

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).unwrap()
}

#[test]
fn feedback_remains_available_while_completion_waits_for_the_durable_registry() {
    let parent = session("01J00000000000000000000000");
    let child = session("01J00000000000000000000001");
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    let mut capability = block_on(SessionChildCapability::init_subagent_control(
        root.clone() as Arc<dyn PrivateDirHandle>,
        "sessions/parent",
        HoldMode::Writable,
    ))
    .unwrap();
    let mut store = Store::new(&mut capability, parent.clone());
    let mut registry = ChildRegistry::new(parent.as_str()).unwrap();
    registry
        .append_one_off(
            child.as_str(),
            ActiveWork {
                id: "r-work".to_owned(),
                request_fingerprint: ContentHash::from_bytes([0; 32]),
                message: "review".to_owned(),
                root_user_intent_context: String::new(),
                root_user_messages: Vec::new(),
                root_user_evidence_complete: false,
                permission_mode: PermissionMode::Yolo,
                created_at_ms: 1,
            },
        )
        .unwrap();
    block_on(store.save(&registry)).unwrap();
    let owner = Owner::new(Registry::new(NoApprovals));
    assert_eq!(block_on(owner.start(child.clone())).unwrap(), StartResult::Started);
    let clock = FixedClock::new();
    let timer = LockGate::default();
    let cancel = CancelToken::new();
    let lock = block_on(store.acquire_lock(&clock, &timer, &cancel)).unwrap();
    drop(lock);
    let directory = root.dir("subagent").unwrap();
    directory.hold_lock("children.lock");
    let mut completing = pin!(owner.complete_slot(
        &mut store,
        &child,
        OneOutcome {
            work_id: "r-work".to_owned(),
            outcome: WorkOutcome::Completed,
            failure: None,
        },
        &clock,
        &timer,
        &cancel
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(completing.as_mut().poll(&mut context).is_pending());

    assert!(owner.slots().try_lock().is_ok());

    assert!(owner.has_running_child(&child));
    assert_eq!(
        block_on(owner.start(child.clone())).unwrap(),
        StartResult::AlreadyRunning
    );
    let mut second_capability = block_on(SessionChildCapability::init_subagent_control(
        root as Arc<dyn PrivateDirHandle>,
        "sessions/parent",
        HoldMode::Writable,
    ))
    .unwrap();
    let mut second_store = Store::new(&mut second_capability, parent);
    assert_eq!(
        block_on(owner.steer(
            &mut second_store,
            &child,
            "r-work",
            "feedback",
            ContentHash::from_bytes([1; 32]),
            "new focus",
            &clock,
            &timer,
            &cancel
        )),
        FeedbackResult::Waiting
    );

    directory.release_lock("children.lock");
    timer.0.store(true, Ordering::SeqCst);
    assert!(completing.as_mut().poll(&mut context).is_ready());
    let observed = block_on(owner.wait(&mut second_store, &child, Duration::ZERO, &clock, &timer, &cancel)).unwrap();
    assert_eq!(observed.phase, Phase::Finished);
    assert_eq!(observed.outcome, Some(WorkOutcome::Completed));
    assert_eq!(
        block_on(owner.steer(
            &mut second_store,
            &child,
            "r-work",
            "late-feedback",
            ContentHash::from_bytes([2; 32]),
            "too late",
            &clock,
            &timer,
            &cancel
        )),
        FeedbackResult::Waiting
    );
}
