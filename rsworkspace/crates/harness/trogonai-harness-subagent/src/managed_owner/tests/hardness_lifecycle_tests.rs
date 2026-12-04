use super::*;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

#[test]
fn failed_stale_completion_cannot_settle_a_newer_running_work_generation() {
    let owner = Owner::new(Registry::new(FakePersistence));
    let child = session(CHILD);
    block_on(owner.start_work(child.clone(), trogonai_harness_types::WorkId::new("new-work").unwrap())).unwrap();
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("new-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let (clock, timer, cancel) = host();
    let lock = block_on(store.acquire_lock(&clock, &timer, &cancel)).unwrap();
    block_on(owner.complete_slot(
        &mut store,
        &child,
        OneOutcome {
            work_id: "old-work".to_owned(),
            outcome: WorkOutcome::Completed,
            failure: None,
        },
        &clock,
        &timer,
        &cancel,
    ));
    drop(lock);
    assert!(
        owner.has_running_child(&child),
        "a stale failure must not settle current work"
    );
    assert_eq!(owner.cancel(&child), Ok(CancelOutcome::Requested));
}

#[test]
fn a_duplicate_completed_step_cannot_erase_an_already_published_cancellation() {
    let owner = Owner::new(Registry::new(FakePersistence));
    let child = session(CHILD);
    block_on(owner.start_work(child.clone(), trogonai_harness_types::WorkId::new("r-work").unwrap())).unwrap();
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("r-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let (clock, timer, cancel) = host();
    owner.cancel(&child).unwrap();
    for _ in 0..2 {
        block_on(owner.complete_slot(
            &mut store,
            &child,
            OneOutcome {
                work_id: "r-work".to_owned(),
                outcome: WorkOutcome::Completed,
                failure: None,
            },
            &clock,
            &timer,
            &cancel,
        ));
    }
    let observation = block_on(owner.wait(&mut store, &child, Duration::ZERO, &clock, &timer, &cancel))
        .expect("duplicate completion must preserve the known published outcome");
    assert_eq!(observation.outcome, Some(WorkOutcome::Cancelled));
}

#[derive(Debug)]
struct LockCheckingWorker {
    slots: Arc<std::sync::Mutex<OwnerSlots>>,
    called_without_owner_lock: Arc<AtomicBool>,
}

#[async_trait(?Send)]
impl ApprovalWaiter for LockCheckingWorker {
    async fn submit_response_after_commit(
        &self,
        _: u64,
        _: PromptResponse,
        _: crate::approval_registry::ApprovalCommit<'_>,
    ) -> Result<ResponseSubmission, PersistenceError> {
        Ok(ResponseSubmission::NoPending)
    }

    fn cancel_approval_turn(&self) {
        self.called_without_owner_lock
            .store(self.slots.try_lock().is_ok(), Ordering::SeqCst);
    }
}

fn preferences() -> TurnPreferences {
    TurnPreferences {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: trogonai_harness_types::ModelId::new("test").unwrap(),
        effort: ReasoningEffort::Auto,
    }
}

fn admission(request: ManagedCaptureRequest) -> AdmissionSnapshot {
    AdmissionSnapshot {
        parent_id: request.parent_id,
        source_id: request.source_id,
        model: request.preferences.model,
        effort: request.preferences.effort,
        permission_mode: PermissionMode::Yolo,
        tool_names: Vec::new(),
        rules: Default::default(),
        grants: Vec::new(),
        permission_state: Default::default(),
        integration_names: Vec::new(),
        authority_generation: 0,
        mcp_view: None,
    }
}

#[derive(Debug)]
struct CompletedServices {
    slots: Arc<std::sync::Mutex<OwnerSlots>>,
}

#[async_trait(?Send)]
impl ManagedTurnServices for CompletedServices {
    async fn capture(&self, request: ManagedCaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        Ok(admission(request))
    }

    async fn run(
        &self,
        _: &mut ManagedTurnContext,
        _: DelegatedQueuedMessage,
        _: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        let mut slots = self.slots.lock().unwrap();
        let slot = slots.slots.first_mut().unwrap();
        slot.worker = Some(Rc::new(LockCheckingWorker {
            slots: Arc::clone(&self.slots),
            called_without_owner_lock: Arc::new(AtomicBool::new(false)),
        }));
        assert!(slot.route.pin(true));
        Ok(RunOutcome::Completed)
    }
}

#[test]
fn cancellation_callbacks_can_reenter_the_managed_owner() {
    let owner = Owner::new(Registry::new(FakePersistence));
    block_on(owner.start(session(CHILD))).unwrap();
    let slots = owner.slots();
    let called = Arc::new(AtomicBool::new(false));
    slots.lock().unwrap().slots[0].worker = Some(Rc::new(LockCheckingWorker {
        slots: Arc::clone(&slots),
        called_without_owner_lock: Arc::clone(&called),
    }));
    owner.cancel(&session(CHILD)).unwrap();
    assert!(
        called.load(Ordering::SeqCst),
        "a callback must not inherit the owner lock"
    );
}

#[test]
fn cancellation_accepted_during_worker_detachment_beats_a_completed_step() {
    let owner = Owner::new(Registry::new(FakePersistence));
    let child = session(CHILD);
    block_on(owner.start(child.clone())).unwrap();
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("r-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let slots = owner.slots();
    let services = CompletedServices {
        slots: Arc::clone(&slots),
    };
    let tracer = Tracer::disabled();
    let (clock, timer, cancel) = host();
    let mut running = pin!(run_one(
        &owner,
        &slots,
        &child,
        &mut store,
        &services,
        preferences(),
        &tracer,
        UnixMillis::new(1),
        &clock,
        &timer,
        &cancel
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(running.as_mut().poll(&mut context).is_pending());
    assert!(slots.try_lock().is_ok());
    owner.cancel(&child).unwrap();
    slots.lock().unwrap().slots[0].route.release();
    let Poll::Ready(outcome) = running.as_mut().poll(&mut context) else {
        panic!("released route must finish");
    };
    assert_eq!(outcome.outcome, WorkOutcome::Cancelled);
}

/// A child that keeps running for a few polls after it is told to stop, as
/// a tool call waiting on a busy server does.
#[derive(Debug, Default)]
struct SlowToStopServices {
    started: AtomicBool,
}

#[async_trait(?Send)]
impl ManagedTurnServices for SlowToStopServices {
    async fn capture(&self, request: ManagedCaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        Ok(admission(request))
    }

    async fn run(
        &self,
        context: &mut ManagedTurnContext,
        _: DelegatedQueuedMessage,
        _: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        self.started.store(true, Ordering::SeqCst);
        let mut polls_after_cancel = 0;
        std::future::poll_fn(|_| {
            if context.cancel.is_cancelled() {
                polls_after_cancel += 1;
                if polls_after_cancel > 2 {
                    return Poll::Ready(Err(ServiceError::Cancelled));
                }
            }
            Poll::Pending
        })
        .await
    }
}

#[test]
fn a_parent_cancellation_is_not_polled_again_while_the_child_winds_down() {
    let owner = Owner::new(Registry::new(FakePersistence));
    let child = session(CHILD);
    block_on(owner.start(child.clone())).unwrap();
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("r-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let slots = owner.slots();
    let services = SlowToStopServices::default();
    let tracer = Tracer::disabled();
    let (clock, timer, cancel) = host();
    let mut running = pin!(run_one(
        &owner,
        &slots,
        &child,
        &mut store,
        &services,
        preferences(),
        &tracer,
        UnixMillis::new(1),
        &clock,
        &timer,
        &cancel
    ));
    let mut context = Context::from_waker(Waker::noop());
    for _ in 0..64 {
        if services.started.load(Ordering::SeqCst) {
            break;
        }
        assert!(running.as_mut().poll(&mut context).is_pending());
    }
    assert!(services.started.load(Ordering::SeqCst), "the child turn starts");
    cancel.cancel();
    let outcome = loop {
        if let Poll::Ready(outcome) = running.as_mut().poll(&mut context) {
            break outcome;
        }
    };
    assert_eq!(outcome.outcome, WorkOutcome::Cancelled);
}

#[test]
fn a_bounded_managed_state_failure_reaches_the_configured_trace() {
    let owner = Owner::new(Registry::new(FakePersistence));
    let child = session(CHILD);
    block_on(owner.start(child.clone())).unwrap();
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    let mut capability = block_on(SessionChildCapability::init_subagent_control(
        root.clone() as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .unwrap();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("r-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let (clock, timer, cancel) = host();
    let lock = block_on(store.acquire_lock(&clock, &timer, &cancel)).unwrap();
    drop(lock);
    root.dir("subagent").unwrap().hold_lock("children.lock");
    let sink = Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
    let tracer = Tracer::new(Arc::new(clock.clone())).with_sink(sink.clone());
    let slots = owner.slots();
    let services = CompletedServices {
        slots: Arc::clone(&slots),
    };
    let outcome = block_on(run_one(
        &owner,
        &slots,
        &child,
        &mut store,
        &services,
        preferences(),
        &tracer,
        UnixMillis::new(1),
        &clock,
        &timer,
        &cancel,
    ));
    assert_eq!(outcome.outcome, WorkOutcome::Failed);
    let trace = sink.written();
    assert!(
        trace.contains("stage=run_snapshot"),
        "missing bounded failure diagnostic: {trace}"
    );
    assert!(!trace.contains(CHILD), "diagnostics must not expose session identity");
}

#[test]
fn cancellation_accepted_while_completion_waits_for_storage_is_not_overwritten() {
    for stop_parent in [false, true] {
        let parent = CancelToken::new();
        let owner = Owner::new(Registry::new(FakePersistence)).with_parent_cancel(parent.clone());
        let child = session(CHILD);
        block_on(owner.start(child.clone())).unwrap();
        let root = MemoryPrivateDir::new();
        root.put_dir("subagent", FileMode::PRIVATE_DIR);
        let mut capability = block_on(SessionChildCapability::init_subagent_control(
            root.clone() as Arc<dyn PrivateDirHandle>,
            SESSION_PATH,
            HoldMode::Writable,
        ))
        .unwrap();
        let mut store = Store::new(&mut capability, session(PARENT));
        let mut registry = ChildRegistry::new(PARENT).unwrap();
        registry.append_one_off(CHILD, active("r-work")).unwrap();
        block_on(store.save(&registry)).unwrap();
        let (clock, timer, cancel) = host();
        drop(block_on(store.acquire_lock(&clock, &timer, &cancel)).unwrap());
        let directory = root.dir("subagent").unwrap();
        directory.hold_lock("children.lock");
        {
            let mut completing = pin!(owner.complete_slot(
                &mut store,
                &child,
                OneOutcome {
                    work_id: "r-work".into(),
                    outcome: WorkOutcome::Completed,
                    failure: None,
                },
                &clock,
                &timer,
                &cancel
            ));
            let mut context = Context::from_waker(Waker::noop());
            assert!(completing.as_mut().poll(&mut context).is_pending());
            if stop_parent {
                parent.cancel();
            } else {
                owner.cancel(&child).unwrap();
            }
            directory.release_lock("children.lock");
            assert!(completing.as_mut().poll(&mut context).is_ready());
        }
        let seen =
            block_on(owner.wait(&mut store, &child, std::time::Duration::ZERO, &clock, &timer, &cancel)).unwrap();
        assert_eq!(seen.outcome, Some(WorkOutcome::Cancelled));
        let saved = block_on(store.load()).unwrap();
        assert_eq!(saved.children[0].last_outcome, Some(WorkOutcome::Cancelled));
    }
}

#[derive(Debug)]
struct CancellableServices {
    child_cancel: std::cell::RefCell<Option<CancelToken>>,
    completed: AtomicBool,
}

#[async_trait(?Send)]
impl ManagedTurnServices for CancellableServices {
    async fn capture(&self, request: ManagedCaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        Ok(admission(request))
    }

    async fn run(
        &self,
        ctx: &mut ManagedTurnContext,
        _: DelegatedQueuedMessage,
        _: AdmissionSnapshot,
    ) -> Result<RunOutcome, ServiceError> {
        *self.child_cancel.borrow_mut() = Some(ctx.cancel.clone());
        ctx.cancel.cancelled().await;
        self.completed.store(true, Ordering::SeqCst);
        Ok(RunOutcome::Completed)
    }
}

#[test]
fn an_active_child_stop_reaches_its_execution_without_cancelling_parent_or_sibling() {
    for stop_parent in [false, true] {
        let owner = Owner::new(Registry::new(FakePersistence));
        let child = session(CHILD);
        let sibling = session("01J00000000000000000000002");
        block_on(owner.start(child.clone())).unwrap();
        block_on(owner.start(sibling.clone())).unwrap();
        let mut capability = held();
        let mut store = Store::new(&mut capability, session(PARENT));
        let mut registry = ChildRegistry::new(PARENT).unwrap();
        registry.append_one_off(CHILD, active("r-work")).unwrap();
        block_on(store.save(&registry)).unwrap();
        let services = CancellableServices {
            child_cancel: std::cell::RefCell::new(None),
            completed: AtomicBool::new(false),
        };
        let slots = owner.slots();
        let tracer = Tracer::disabled();
        let (clock, timer, parent) = host();
        let mut running = pin!(run_one(
            &owner,
            &slots,
            &child,
            &mut store,
            &services,
            preferences(),
            &tracer,
            UnixMillis::new(1),
            &clock,
            &timer,
            &parent
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(running.as_mut().poll(&mut cx).is_pending());
        let child_cancel = services.child_cancel.borrow().clone().unwrap();
        assert!(!Arc::ptr_eq(child_cancel.as_flag(), parent.as_flag()));
        if stop_parent {
            parent.cancel();
        } else {
            assert_eq!(owner.cancel(&child), Ok(CancelOutcome::Requested));
        }
        let Poll::Ready(outcome) = running.as_mut().poll(&mut cx) else {
            panic!("stop must reach active execution");
        };
        assert!(services.completed.load(Ordering::SeqCst));
        assert_eq!(outcome.outcome, WorkOutcome::Cancelled);
        assert_eq!(parent.is_cancelled(), stop_parent);
        assert!(
            !slots
                .lock()
                .unwrap()
                .slots
                .iter()
                .find(|slot| slot.child_id == sibling)
                .unwrap()
                .cancel
                .is_cancelled()
        );
    }
}

#[test]
fn a_bounded_completion_failure_is_traced_and_wakes_waiters_without_false_success() {
    let (clock, timer, cancel) = host();
    let sink = Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
    let tracer = Arc::new(Tracer::new(Arc::new(clock.clone())).with_sink(sink.clone()));
    let owner = Owner::new(Registry::new(FakePersistence)).with_tracer(tracer);
    let child = session(CHILD);
    block_on(owner.start(child.clone())).unwrap();
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    let mut capability = block_on(SessionChildCapability::init_subagent_control(
        root.clone() as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .unwrap();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("r-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    drop(block_on(store.acquire_lock(&clock, &timer, &cancel)).unwrap());
    let directory = root.dir("subagent").unwrap();
    directory.hold_lock("children.lock");
    block_on(owner.complete_slot(
        &mut store,
        &child,
        OneOutcome {
            work_id: "r-work".into(),
            outcome: WorkOutcome::Failed,
            failure: Some(trogonai_harness_types::recovery::ModelFailureDiagnostic::new(
                "sensitive-provider-detail",
            )),
        },
        &clock,
        &timer,
        &cancel,
    ));
    let trace = sink.written();
    assert!(trace.contains("stage=state_lock"), "{trace}");
    assert!(!trace.contains(CHILD) && !trace.contains("sensitive-provider-detail"));
    directory.release_lock("children.lock");
    assert_eq!(
        block_on(owner.wait(&mut store, &child, std::time::Duration::ZERO, &clock, &timer, &cancel)),
        Err(WaitError::StateUnavailable)
    );
    assert_eq!(block_on(store.load()).unwrap(), registry);
    assert!(!owner.has_running_child(&child));
}

#[test]
fn a_stop_after_completion_admission_is_explicitly_too_late() {
    let parent = CancelToken::new();
    let owner = Owner::new(Registry::new(FakePersistence)).with_parent_cancel(parent.clone());
    let child = session(CHILD);
    block_on(owner.start(child.clone())).unwrap();
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    let mut capability = block_on(SessionChildCapability::init_subagent_control(
        root.clone() as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .unwrap();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("r-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let (clock, timer, cancel) = host();
    let gate = root.faults().hold_file_sync();
    {
        let mut publishing = pin!(owner.complete_slot(
            &mut store,
            &child,
            OneOutcome {
                work_id: "r-work".into(),
                outcome: WorkOutcome::Completed,
                failure: None,
            },
            &clock,
            &timer,
            &cancel
        ));
        let mut cx = Context::from_waker(Waker::noop());
        assert!(publishing.as_mut().poll(&mut cx).is_pending());
        assert!(gate.entered());
        assert!(owner.slots().try_lock().is_ok());
        parent.cancel();
        assert_eq!(owner.cancel(&child), Err(CancelError::AlreadySettling));
        assert_eq!(
            block_on(owner.start(child.clone())).unwrap(),
            StartResult::AlreadyRunning
        );
        gate.release();
        assert!(publishing.as_mut().poll(&mut cx).is_ready());
    }
    assert_eq!(owner.cancel(&child), Ok(CancelOutcome::AlreadySettled));
    let saved = block_on(store.load()).unwrap();
    assert_eq!(saved.children[0].last_outcome, Some(WorkOutcome::Completed));
    assert_eq!(
        block_on(owner.wait(&mut store, &child, std::time::Duration::ZERO, &clock, &timer, &cancel))
            .unwrap()
            .outcome,
        Some(WorkOutcome::Completed)
    );
}

#[test]
fn healing_a_file_sync_gate_releases_its_waiters_and_host_locks() {
    let root = MemoryPrivateDir::new();
    let name = trogonai_harness_host::private_state::LeafName::new("gate-test").unwrap();
    let file = block_on(root.open_or_create_child_file(&name, FileMode::PRIVATE_FILE))
        .unwrap()
        .into_handle();
    let gate = root.faults().hold_file_sync();
    let mut syncing = pin!(file.sync());
    let mut cx = Context::from_waker(Waker::noop());
    assert!(syncing.as_mut().poll(&mut cx).is_pending());
    assert!(gate.entered());
    assert!(block_on(file.stat()).is_ok());
    assert!(block_on(root.children()).is_ok());
    root.faults().heal();
    assert!(syncing.as_mut().poll(&mut cx).is_ready());
}

#[test]
fn a_stale_completion_cannot_seal_or_settle_a_newer_work_generation() {
    let owner = Owner::new(Registry::new(FakePersistence));
    let child = session(CHILD);
    block_on(owner.start_work(child.clone(), trogonai_harness_types::WorkId::new("new-work").unwrap())).unwrap();
    let mut capability = held();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("new-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let (clock, timer, cancel) = host();
    block_on(owner.complete_slot(
        &mut store,
        &child,
        OneOutcome {
            work_id: "old-work".into(),
            outcome: WorkOutcome::Completed,
            failure: None,
        },
        &clock,
        &timer,
        &cancel,
    ));
    assert_eq!(block_on(store.load()).unwrap(), registry);
    assert!(owner.has_running_child(&child));
    assert_eq!(owner.cancel(&child), Ok(CancelOutcome::Requested));
    block_on(owner.complete_slot(
        &mut store,
        &child,
        OneOutcome {
            work_id: "new-work".into(),
            outcome: WorkOutcome::Completed,
            failure: None,
        },
        &clock,
        &timer,
        &cancel,
    ));
    assert_eq!(owner.cancel(&child), Ok(CancelOutcome::AlreadyCancelled));
    assert_eq!(
        block_on(store.load()).unwrap().children[0].last_outcome,
        Some(WorkOutcome::Cancelled)
    );
}

#[test]
fn explicit_cancel_join_preserves_cancellation_while_owner_close_interrupts() {
    for close in [false, true] {
        let owner = Owner::new(Registry::new(FakePersistence));
        let child = session(CHILD);
        block_on(owner.start(child.clone())).unwrap();
        let mut capability = held();
        let mut store = Store::new(&mut capability, session(PARENT));
        let (clock, timer, cancel) = host();
        if close {
            owner.close();
        } else {
            let mut joining = pin!(owner.cancel_and_join(&mut store, &child, &clock, &timer, &cancel));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(joining.as_mut().poll(&mut cx).is_pending());
        }
        let slots = owner.slots();
        let guard = slots.lock().unwrap();
        assert!(guard.slots[0].cancel.is_cancelled());
        assert_eq!(guard.slots[0].shutdown, close);
    }
}

#[test]
fn an_unidentified_snapshot_failure_cannot_leave_legacy_waiters_running() {
    let owner = Owner::new(Registry::new(FakePersistence));
    let child = session(CHILD);
    block_on(owner.start(child.clone())).unwrap();
    let root = MemoryPrivateDir::new();
    root.put_dir("subagent", FileMode::PRIVATE_DIR);
    let mut capability = block_on(SessionChildCapability::init_subagent_control(
        root.clone() as Arc<dyn PrivateDirHandle>,
        SESSION_PATH,
        HoldMode::Writable,
    ))
    .unwrap();
    let mut store = Store::new(&mut capability, session(PARENT));
    let mut registry = ChildRegistry::new(PARENT).unwrap();
    registry.append_one_off(CHILD, active("r-work")).unwrap();
    block_on(store.save(&registry)).unwrap();
    let (clock, timer, cancel) = host();
    drop(block_on(store.acquire_lock(&clock, &timer, &cancel)).unwrap());
    let directory = root.dir("subagent").unwrap();
    directory.hold_lock("children.lock");
    let slots = owner.slots();
    let services = CompletedServices {
        slots: Arc::clone(&slots),
    };
    let tracer = Tracer::disabled();
    let outcome = block_on(run_one(
        &owner,
        &slots,
        &child,
        &mut store,
        &services,
        preferences(),
        &tracer,
        UnixMillis::new(1),
        &clock,
        &timer,
        &cancel,
    ));
    assert_eq!(outcome.outcome, WorkOutcome::Failed);
    directory.release_lock("children.lock");
    block_on(owner.complete_slot(&mut store, &child, outcome, &clock, &timer, &cancel));
    assert_eq!(
        block_on(owner.wait(&mut store, &child, std::time::Duration::ZERO, &clock, &timer, &cancel)),
        Err(WaitError::StateUnavailable)
    );
    assert!(!owner.has_running_child(&child));
    assert_eq!(block_on(store.load()).unwrap(), registry);
}

#[test]
fn an_admitted_snapshot_failure_keeps_its_work_identity_for_terminal_publication() {
    for stopped in [false, true] {
        let owner = Owner::new(Registry::new(FakePersistence));
        let child = session(CHILD);
        block_on(owner.start_work(child.clone(), trogonai_harness_types::WorkId::new("r-work").unwrap())).unwrap();
        let root = MemoryPrivateDir::new();
        root.put_dir("subagent", FileMode::PRIVATE_DIR);
        let mut capability = block_on(SessionChildCapability::init_subagent_control(
            root.clone() as Arc<dyn PrivateDirHandle>,
            SESSION_PATH,
            HoldMode::Writable,
        ))
        .unwrap();
        let mut store = Store::new(&mut capability, session(PARENT));
        let mut registry = ChildRegistry::new(PARENT).unwrap();
        registry.append_one_off(CHILD, active("r-work")).unwrap();
        block_on(store.save(&registry)).unwrap();
        let (clock, timer, parent) = host();
        drop(block_on(store.acquire_lock(&clock, &timer, &parent)).unwrap());
        let directory = root.dir("subagent").unwrap();
        directory.hold_lock("children.lock");
        if stopped {
            parent.cancel();
        }
        let slots = owner.slots();
        let services = CompletedServices {
            slots: Arc::clone(&slots),
        };
        let tracer = Tracer::disabled();
        let outcome = block_on(run_one(
            &owner,
            &slots,
            &child,
            &mut store,
            &services,
            preferences(),
            &tracer,
            UnixMillis::new(1),
            &clock,
            &timer,
            &parent,
        ));
        let expected = if stopped {
            WorkOutcome::Cancelled
        } else {
            WorkOutcome::Failed
        };
        assert_eq!(outcome.work_id, "r-work");
        assert_eq!(outcome.outcome, expected);
        directory.release_lock("children.lock");
        let cleanup = CancelToken::new();
        block_on(owner.complete_slot(&mut store, &child, outcome, &clock, &timer, &cleanup));
        assert_eq!(
            block_on(owner.wait(&mut store, &child, std::time::Duration::ZERO, &clock, &timer, &cleanup))
                .unwrap()
                .outcome,
            Some(expected)
        );
        assert_eq!(block_on(store.load()).unwrap().children[0].last_outcome, Some(expected));
    }
}

#[test]
fn failed_completion_storage_reports_unconfirmed_without_claiming_absent_bytes() {
    for after_rename in [false, true] {
        let (clock, timer, cancel) = host();
        let sink = Arc::new(trogonai_harness_host::trace::CapturingTraceSink::new());
        let tracer = Arc::new(Tracer::new(Arc::new(clock.clone())).with_sink(sink.clone()));
        let owner = Owner::new(Registry::new(FakePersistence)).with_tracer(tracer);
        let child = session(CHILD);
        block_on(owner.start_work(child.clone(), trogonai_harness_types::WorkId::new("r-work").unwrap())).unwrap();
        let root = MemoryPrivateDir::new();
        root.put_dir("subagent", FileMode::PRIVATE_DIR);
        let mut capability = block_on(SessionChildCapability::init_subagent_control(
            root.clone() as Arc<dyn PrivateDirHandle>,
            SESSION_PATH,
            HoldMode::Writable,
        ))
        .unwrap();
        let mut store = Store::new(&mut capability, session(PARENT));
        let mut registry = ChildRegistry::new(PARENT).unwrap();
        registry.append_one_off(CHILD, active("r-work")).unwrap();
        block_on(store.save(&registry)).unwrap();
        drop(block_on(store.acquire_lock(&clock, &timer, &cancel)).unwrap());
        if after_rename {
            root.faults().fail_dir_sync();
        } else {
            root.faults().fail_file_sync();
        }
        block_on(owner.complete_slot(
            &mut store,
            &child,
            OneOutcome {
                work_id: "r-work".into(),
                outcome: WorkOutcome::Completed,
                failure: None,
            },
            &clock,
            &timer,
            &cancel,
        ));
        let trace = sink.written();
        assert!(trace.contains("stage=state_save outcome=unconfirmed"), "{trace}");
        assert!(!trace.contains("not_saved") && !trace.contains(CHILD));
        root.faults().heal();
        assert_eq!(
            block_on(owner.wait(&mut store, &child, std::time::Duration::ZERO, &clock, &timer, &cancel)),
            Err(WaitError::StateUnavailable)
        );
        let saved = block_on(store.load()).unwrap();
        assert_eq!(
            saved.children[0].last_outcome,
            if after_rename {
                Some(WorkOutcome::Completed)
            } else {
                None
            }
        );
    }
}
