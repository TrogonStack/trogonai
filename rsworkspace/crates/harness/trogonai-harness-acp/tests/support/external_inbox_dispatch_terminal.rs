use super::*;
use std::sync::atomic::AtomicU64;
use std::time::SystemTime;
use trogonai_harness_host::handoff::ClaimAccess;
use trogonai_harness_host::journal::JournalStoreError;

use trogonai_harness_host::Timer;

struct BackendClock {
    native: SystemClock,
    wall_advance_millis: AtomicU64,
}

impl BackendClock {
    fn new() -> Self {
        Self {
            native: SystemClock::new(),
            wall_advance_millis: AtomicU64::new(0),
        }
    }

    fn advance_past(&self, deadline: UnixMillis) {
        let now = UnixMillis::from_system_time(self.now()).unwrap();
        let advance = deadline.as_millis().saturating_sub(now.as_millis()).saturating_add(1);
        self.wall_advance_millis.fetch_add(
            u64::try_from(advance).expect("forward backend wall-clock step"),
            Ordering::SeqCst,
        );
        assert!(UnixMillis::from_system_time(self.now()).unwrap() > deadline);
    }
}

impl Clock for BackendClock {
    fn now(&self) -> SystemTime {
        self.native.now() + Duration::from_millis(self.wall_advance_millis.load(Ordering::SeqCst))
    }

    fn elapsed(&self) -> Duration {
        self.native.elapsed()
    }
}

#[derive(Clone, Copy)]
enum Terminal {
    Deadline,
    BackendCancelled,
}

fn backend_store(
    root: Arc<dyn PrivateDirHandle>,
    clock: Arc<BackendClock>,
    cancel: CancelToken,
) -> Arc<DurableJournalStore> {
    Arc::new(
        DurableJournalStore::new(
            PrivateStore::new(root),
            clock,
            Arc::new(BlockingTimer),
            cancel,
            DurableJournalLimits::new(32 * 1024 * 1024, Duration::from_secs(2)).unwrap(),
        )
        .unwrap(),
    )
}

fn terminal_request(
    clock: &BackendClock,
    worker: &str,
    predecessor: Option<trogonai_harness_host::journal::JournalEpoch>,
) -> ClaimRequest {
    let now = UnixMillis::from_system_time(clock.now()).unwrap();
    ClaimRequest {
        journal_id: journal_id(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(now.as_millis() + 60_000),
        recovery_limit: RecoveryLimit::new(4).unwrap(),
    }
}

fn terminal_during_storage_confirmation(style: CompletionStyle, terminal: Terminal) {
    let directory = Directory::new();
    let clock = Arc::new(BackendClock::new());
    let backend_cancel = CancelToken::new();
    let store = backend_store(
        open_private_dir(&directory.0).unwrap(),
        clock.clone(),
        backend_cancel.clone(),
    );
    let claim = block_on(async {
        let mut journal = Journal::open(store.clone(), journal_id()).await.unwrap();
        journal
            .append(JournalEvent::TurnProgress(Box::new(progress())))
            .await
            .unwrap();
        journal
            .append(JournalEvent::ToolIntent(vec![operation().call]))
            .await
            .unwrap();
        store
            .claim(terminal_request(clock.as_ref(), "terminal-original-worker", None))
            .await
            .unwrap()
    });
    let (events_tx, mut events) = async_mpsc::unbounded();
    let observation = Arc::new(Observation {
        contended: AtomicBool::new(false),
        events: events_tx.clone(),
    });
    let activity = Arc::new(Activity::default());
    let owner = LockOwner::start(directory.0.clone(), activity.clone(), events_tx);
    let observed: Arc<dyn PrivateDirHandle> = Arc::new(ObservedDirectory {
        inner: open_private_dir(&directory.0).unwrap(),
        observation: observation.clone(),
    });
    let actual = match style {
        CompletionStyle::Pending => observed,
        CompletionStyle::Ready => Arc::new(HandoffDirectory {
            inner: observed,
            control: owner.control.clone(),
        }) as Arc<dyn PrivateDirHandle>,
    };
    let inbox = ExternalInbox::new(
        backend_store(actual, clock.clone(), backend_cancel.clone()),
        journal_id(),
        producer(),
    );
    block_on(inbox.register(&claim, operation())).expect("real registration precedes dispatch");
    let prefix = block_on(store.load(&journal_id(), LoadBounds::default())).unwrap();
    let transport = Transport {
        producer: producer(),
        store: store.clone(),
        claim: claim.clone(),
        directory: directory.0.clone(),
        style,
        control: owner.control.clone(),
    };
    let operation_id = operation().id;
    let finished = AtomicBool::new(false);
    let finished_before_terminal = AtomicBool::new(false);
    let terminal_triggered = AtomicBool::new(false);
    let polls_before_terminal = AtomicUsize::new(usize::MAX);
    let drops_before_terminal = AtomicUsize::new(usize::MAX);
    let work = futures_util::future::join(
        async {
            let result = inbox.dispatch(&claim, &operation_id, &transport).await;
            finished.store(true, Ordering::SeqCst);
            result
        },
        async {
            match events.next().await.expect("actual contention or finite owner timeout") {
                Event::Contended => {
                    activity.sibling_progressed.store(true, Ordering::SeqCst);
                    finished_before_terminal.store(finished.load(Ordering::SeqCst), Ordering::SeqCst);
                    polls_before_terminal.store(activity.polls.load(Ordering::SeqCst), Ordering::SeqCst);
                    drops_before_terminal.store(activity.future_drops.load(Ordering::SeqCst), Ordering::SeqCst);
                    match terminal {
                        Terminal::Deadline => clock.advance_past(claim.deadline()),
                        Terminal::BackendCancelled => backend_cancel.cancel(),
                    }
                    terminal_triggered.store(true, Ordering::SeqCst);
                    owner.control.release();
                }
                Event::OwnerTimedOut => {
                    panic!("native owner timeout cannot establish terminal behavior")
                }
            }
        },
    );
    let (dispatched, ()) = match block_on(futures_util::future::select(
        Box::pin(work),
        Box::pin(BlockingTimer.sleep(WAIT)),
    )) {
        futures_util::future::Either::Left((completed, _)) => completed,
        futures_util::future::Either::Right(((), pending)) => {
            drop(pending);
            panic!("the existing fixture guard cannot establish terminal dispatch success");
        }
    };
    owner.finish();
    assert!(observation.contended.load(Ordering::SeqCst));
    assert!(activity.attempted_seen.load(Ordering::SeqCst));
    assert!(activity.lock_acquired.load(Ordering::SeqCst));
    assert!(activity.sibling_progressed.load(Ordering::SeqCst));
    assert!(activity.lock_released.load(Ordering::SeqCst));
    assert!(terminal_triggered.load(Ordering::SeqCst));
    assert!(finished.load(Ordering::SeqCst));
    assert_eq!(activity.invocations.load(Ordering::SeqCst), 1);
    assert_eq!(polls_before_terminal.load(Ordering::SeqCst), 1);
    assert_eq!(activity.polls.load(Ordering::SeqCst), 1);
    assert_eq!(activity.future_drops.load(Ordering::SeqCst), 1);
    assert_eq!(
        activity.ready_seen.load(Ordering::SeqCst),
        matches!(style, CompletionStyle::Ready),
    );

    let inspector = backend_store(
        open_private_dir(&directory.0).unwrap(),
        clock.clone(),
        CancelToken::new(),
    );
    let attempted = block_on(inspector.load(&journal_id(), LoadBounds::default())).unwrap();
    assert_eq!(attempted.events.len(), prefix.events.len() + 1);
    let inspector_inbox = ExternalInbox::new(inspector.clone(), journal_id(), producer());
    assert_eq!(
        block_on(inspector_inbox.dispatch_status(&operation_id)).unwrap(),
        DispatchState::Attempted,
        "terminal authority cannot publish the captured acceptance",
    );
    assert_eq!(block_on(inspector.settlement(&claim)).unwrap(), None);
    match terminal {
        Terminal::Deadline => {
            assert!(!backend_cancel.is_cancelled());
            assert_eq!(
                block_on(inspector.confirm_claim(&claim, ClaimAccess::Execution)),
                Err(HandoffError::Deadline),
                "the real backend confirms claim expiry after actual lock release",
            );
        }
        Terminal::BackendCancelled => {
            assert!(backend_cancel.is_cancelled());
            assert_eq!(
                block_on(store.confirm_claim(&claim, ClaimAccess::Execution)),
                Err(HandoffError::Storage(JournalStoreError::Unavailable)),
                "the original actual backend token stops authority confirmation",
            );
            assert_eq!(
                block_on(inspector.confirm_claim(&claim, ClaimAccess::Execution)),
                Ok(()),
                "backend cancellation is not a claim takeover or expiry",
            );
        }
    }

    assert!(
        !finished_before_terminal.load(Ordering::SeqCst),
        "storage uncertainty must retain the dispatch until actual terminal authority or cancellation",
    );
    match terminal {
        Terminal::Deadline => assert_eq!(dispatched, Err(ExternalWorkError::Authority(HandoffError::Deadline)),),
        Terminal::BackendCancelled => assert_eq!(
            dispatched,
            Err(ExternalWorkError::Authority(HandoffError::Storage(
                JournalStoreError::Unavailable,
            ))),
        ),
    }
    if matches!(style, CompletionStyle::Pending) {
        assert_eq!(drops_before_terminal.load(Ordering::SeqCst), 0);
    }

    let retry_claim = match terminal {
        Terminal::Deadline => block_on(inspector.claim(terminal_request(
            clock.as_ref(),
            "terminal-successor-worker",
            Some(claim.epoch()),
        )))
        .expect("a fresh actual successor owns reconciliation after expiry"),
        Terminal::BackendCancelled => claim.clone(),
    };
    let before_retry = block_on(inspector.load(&journal_id(), LoadBounds::default())).unwrap();
    assert_eq!(
        block_on(inspector_inbox.dispatch(&retry_claim, &operation_id, &transport)),
        Err(ExternalWorkError::NeedsReconciliation),
        "an attempted operation cannot become a new dispatch after a terminal outcome",
    );
    assert_eq!(activity.invocations.load(Ordering::SeqCst), 1);
    assert_eq!(activity.polls.load(Ordering::SeqCst), 1);
    assert_eq!(
        block_on(inspector.load(&journal_id(), LoadBounds::default())).unwrap(),
        before_retry,
        "reconciliation refusal cannot append or resend the operation",
    );
}

#[test]
fn pending_dispatch_stops_at_confirmed_expiry_without_resending() {
    terminal_during_storage_confirmation(CompletionStyle::Pending, Terminal::Deadline);
}

#[test]
fn ready_dispatch_discards_its_receipt_at_confirmed_expiry_without_resending() {
    terminal_during_storage_confirmation(CompletionStyle::Ready, Terminal::Deadline);
}

#[test]
fn pending_dispatch_stops_on_actual_backend_cancellation_without_resending() {
    terminal_during_storage_confirmation(CompletionStyle::Pending, Terminal::BackendCancelled);
}

#[test]
fn ready_dispatch_discards_its_receipt_on_actual_backend_cancellation_without_resending() {
    terminal_during_storage_confirmation(CompletionStyle::Ready, Terminal::BackendCancelled);
}
