#![allow(clippy::expect_used)]
//! Portable host scheduling through real journal, worker and provider boundaries.

#[path = "../examples/support/worker_capacity_host.rs"]
mod host;

use std::cell::{Cell, RefCell};
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerInbox, WorkerSession};
use trogonai_harness_acp::worker_scheduler::{
    CapacityKind, HintDisposition, SchedulerBounds, SchedulerError, WorkerActivationSource, WorkerBinding,
    WorkerScheduler,
};
use trogonai_harness_agent::portable_journal::JournalInputId;
use trogonai_harness_host::handoff::{ClaimRequest, HandoffStore, RecoveryLimit, Settlement, WorkerClaim, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore, OfflineTransport};
use trogonai_harness_types::UnixMillis;

type Scheduler = WorkerScheduler<OfflineTransport>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ActivationPause {
    None,
    BeforeClaim,
    AfterClaim,
}

struct Source {
    model: Arc<host::ScriptedModel>,
    clock: Arc<FixedClock>,
    store: Arc<MemoryJournalStore>,
    identity: usize,
    activations: Cell<usize>,
    predecessor: Cell<Option<JournalEpoch>>,
    fail_next: Cell<bool>,
    wrong_session: Cell<bool>,
    wrong_journal: Cell<bool>,
    pause: Cell<ActivationPause>,
    retry_request: RefCell<Option<ClaimRequest>>,
    last_claim: RefCell<Option<WorkerClaim>>,
}

impl Source {
    async fn registered(
        identity: usize,
        hold: bool,
        clock: Arc<FixedClock>,
        store: Arc<MemoryJournalStore>,
    ) -> (Rc<Self>, WorkerBinding) {
        let model = Arc::new(host::ScriptedModel::default());
        model.hold.store(hold, Ordering::SeqCst);
        let established = host::runtime(model.clone(), clock.clone(), identity)
            .await
            .expect("host-established canonical session");
        let binding = WorkerBinding {
            session: established.id().clone(),
            journal: JournalId::new(format!("scheduler-{identity}")).expect("fixture scope"),
        };
        drop(established);
        (
            Rc::new(Self {
                model,
                clock,
                store,
                identity,
                activations: Cell::new(0),
                predecessor: Cell::new(None),
                fail_next: Cell::new(false),
                wrong_session: Cell::new(false),
                wrong_journal: Cell::new(false),
                pause: Cell::new(ActivationPause::None),
                retry_request: RefCell::new(None),
                last_claim: RefCell::new(None),
            }),
            binding,
        )
    }
}

#[async_trait(?Send)]
impl WorkerActivationSource<OfflineTransport> for Source {
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
        self.activations.set(self.activations.get() + 1);
        if self.fail_next.replace(false) {
            return Err(WorkerError::Admission("host activation unavailable".to_owned()));
        }
        if self.pause.get() == ActivationPause::BeforeClaim {
            return std::future::pending().await;
        }
        let identity = if self.wrong_session.get() {
            self.identity + 100
        } else {
            self.identity
        };
        let runtime = host::runtime(self.model.clone(), self.clock.clone(), identity)
            .await
            .map_err(WorkerError::Admission)?;
        if !self.wrong_session.get() && runtime.id() != &binding.session {
            return Err(WorkerError::Admission("host binding mismatch".to_owned()));
        }
        let retained = self.retry_request.borrow_mut().take();
        let request = retained.unwrap_or(ClaimRequest {
            journal_id: if self.wrong_journal.get() {
                JournalId::new("unregistered-claim").expect("fixture journal")
            } else {
                binding.journal.clone()
            },
            worker: WorkerId::new(format!("activation-{}", self.activations.get()))?,
            predecessor: self.predecessor.get(),
            deadline: UnixMillis::new(60_000),
            recovery_limit: RecoveryLimit::default(),
        });
        if self.pause.get() == ActivationPause::AfterClaim {
            let claim = self.store.claim(request.clone()).await?;
            self.last_claim.replace(Some(claim));
            self.retry_request.replace(Some(request));
            return std::future::pending().await;
        }
        let worker = WorkerSession::claim(runtime, self.store.clone(), request).await?;
        self.last_claim.replace(Some(worker.claim_receipt().clone()));
        self.predecessor.set(Some(worker.claim_receipt().epoch()));
        Ok(worker)
    }
}

fn bounds(registered: usize, ready: usize, hint_bytes: usize, active: usize) -> SchedulerBounds {
    SchedulerBounds {
        registered_scopes: NonZeroUsize::new(registered).expect("positive registration budget"),
        ready_scopes: NonZeroUsize::new(ready).expect("positive ready budget"),
        hint_bytes: NonZeroUsize::new(hint_bytes).expect("positive hint budget"),
        active_workers: NonZeroUsize::new(active).expect("positive worker budget"),
    }
}

fn input(value: &str) -> JournalInputId {
    JournalInputId::new(value).expect("fixture input identity")
}

async fn enqueue(store: Arc<MemoryJournalStore>, binding: &WorkerBinding, id: &str) {
    WorkerInbox::new(store, binding.journal.clone())
        .enqueue(input(id), "run only after host scheduling", &[])
        .await
        .expect("durably accepted input");
}

#[test]
fn rescanning_registered_work_keeps_a_held_session_serial_while_another_session_progresses() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first_source, first_binding) = Source::registered(1, true, clock.clone(), store.clone()).await;
        let (second_source, second_binding) = Source::registered(2, false, clock, store.clone()).await;
        enqueue(store.clone(), &first_binding, "first").await;
        enqueue(store.clone(), &first_binding, "second").await;
        enqueue(store.clone(), &second_binding, "first").await;
        let scheduler = Scheduler::new(bounds(2, 2, 64, 2));
        let first_scope = scheduler
            .register(first_binding.clone(), store.clone(), first_source.clone())
            .expect("explicit first host registration");
        let _second_scope = scheduler
            .register(second_binding.clone(), store.clone(), second_source.clone())
            .expect("explicit second host registration");
        assert_eq!(first_source.activations.get(), 0);
        assert_eq!(second_source.activations.get(), 0);
        assert_eq!(first_source.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(second_source.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(
            scheduler
                .rescan()
                .await
                .expect("recover durable readiness")
                .queued_scopes,
            2
        );
        assert_eq!(first_source.activations.get(), 0);
        assert_eq!(second_source.activations.get(), 0);
        assert_eq!(scheduler.stats().ready_scopes, 2);

        let first = scheduler
            .next()
            .await
            .expect("first activation")
            .expect("ready first scope");
        assert_eq!(first.binding(), &first_binding);
        assert_eq!(first_source.model.requests.load(Ordering::SeqCst), 0);
        let mut held = Box::pin(first.run());
        assert!(matches!(
            held.as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref())),
            Poll::Pending
        ));
        assert_eq!(scheduler.stats().active_workers, 1);
        assert_eq!(first_source.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(first_source.model.live_streams.load(Ordering::SeqCst), 1);
        assert_eq!(
            scheduler
                .notify(&first_scope, input("second"))
                .expect("retain a later hint"),
            HintDisposition::Queued
        );
        assert_eq!(
            scheduler
                .notify(&first_scope, input("second"))
                .expect("exact duplicate hint"),
            HintDisposition::Duplicate
        );
        let second = scheduler
            .next()
            .await
            .expect("unrelated activation")
            .expect("ready unrelated scope");
        assert_eq!(second.binding(), &second_binding);
        assert_eq!(scheduler.stats().active_workers, 2);
        assert_eq!(second_source.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(
            second.run().await.expect("actual unrelated turn"),
            Settlement::Completed
        );
        assert_eq!(scheduler.stats().active_workers, 1);
        assert_eq!(second_source.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(first_source.model.requests.load(Ordering::SeqCst), 1);
        assert!(scheduler.next().await.expect("no duplicate active session").is_none());

        drop(held);
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(first_source.model.live_streams.load(Ordering::SeqCst), 0);
        first_source.model.hold.store(false, Ordering::SeqCst);
        scheduler.rescan().await.expect("recover stopped execution resources");
        let recovered = scheduler
            .next()
            .await
            .expect("fresh host claim")
            .expect("durable first work");
        assert_eq!(recovered.binding(), &first_binding);
        assert_eq!(
            recovered.run().await.expect("recovered real worker"),
            Settlement::Completed
        );
        assert_eq!(scheduler.stats().active_workers, 0);
    });
}

#[test]
fn ready_pressure_and_foreign_hints_cannot_lose_durable_work_or_restart_stopped_scopes() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first_source, first_binding) = Source::registered(3, false, clock.clone(), store.clone()).await;
        let (second_source, second_binding) = Source::registered(4, false, clock, store.clone()).await;
        enqueue(store.clone(), &first_binding, "first").await;
        enqueue(store.clone(), &second_binding, "second").await;
        let scheduler = Scheduler::new(bounds(2, 1, 16, 1));
        let first = scheduler
            .register(first_binding, store.clone(), first_source.clone())
            .expect("first registered scope");
        let second = scheduler
            .register(second_binding.clone(), store.clone(), second_source.clone())
            .expect("second registered scope");
        assert_eq!(
            scheduler.notify(&first, input("one")).expect("ready hint"),
            HintDisposition::Queued
        );
        assert_eq!(
            scheduler
                .notify(&second, input("two"))
                .expect("truthful scheduling disposition"),
            HintDisposition::Deferred(CapacityKind::ReadyScopes)
        );
        assert_eq!(
            WorkerInbox::new(store.clone(), second_binding.journal)
                .reconnect()
                .await
                .expect("durable deferred input")
                .pending_inputs()
                .count(),
            1
        );
        let foreign = Scheduler::new(bounds(2, 1, 16, 1));
        assert!(matches!(
            foreign.notify(&first, input("foreign")),
            Err(SchedulerError::Unregistered)
        ));
        scheduler.stop(&second).expect("explicit host stop");
        assert!(matches!(
            scheduler.notify(&second, input("after-stop")),
            Err(SchedulerError::Stopped)
        ));
        scheduler.rescan().await.expect("stopped scopes remain stopped");
        assert_eq!(second_source.activations.get(), 0);
        assert_eq!(second_source.model.requests.load(Ordering::SeqCst), 0);
        scheduler.close(&first).expect("explicit host close");
        assert!(matches!(
            scheduler.notify(&first, input("after-close")),
            Err(SchedulerError::Closed)
        ));
        assert!(scheduler.next().await.expect("closed scope is not activated").is_none());
        assert_eq!(first_source.activations.get(), 0);
    });
}

#[test]
fn an_activation_error_releases_its_permit_and_keeps_the_durable_scope_ready_for_retry() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (source, binding) = Source::registered(5, false, clock, store.clone()).await;
        enqueue(store.clone(), &binding, "retained").await;
        let scheduler = Scheduler::new(bounds(1, 1, 32, 1));
        scheduler
            .register(binding.clone(), store.clone(), source.clone())
            .expect("trusted scope");
        scheduler.rescan().await.expect("durable ready work");
        source.fail_next.set(true);
        assert!(matches!(
            scheduler.next().await,
            Err(SchedulerError::Worker(WorkerError::Admission(_)))
        ));
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(scheduler.stats().ready_scopes, 1);
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(
            WorkerInbox::new(store, binding.journal)
                .reconnect()
                .await
                .expect("retained work")
                .pending_inputs()
                .count(),
            1
        );
        let retry = scheduler
            .next()
            .await
            .expect("host activation recovered")
            .expect("ready scope retained");
        assert_eq!(
            retry.run().await.expect("real worker settlement"),
            Settlement::Completed
        );
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn a_claimed_worker_with_the_wrong_session_or_journal_is_refused_before_model_execution() {
    block_on(async {
        for wrong_session in [true, false] {
            let clock = Arc::new(FixedClock::new());
            let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
            let (source, binding) = Source::registered(6, false, clock, store.clone()).await;
            source.wrong_session.set(wrong_session);
            source.wrong_journal.set(!wrong_session);
            enqueue(store.clone(), &binding, "retained").await;
            let scheduler = Scheduler::new(bounds(1, 1, 32, 1));
            scheduler
                .register(binding.clone(), store.clone(), source.clone())
                .expect("host-registered intended scope");
            scheduler.rescan().await.expect("intended scope ready");
            assert!(matches!(scheduler.next().await, Err(SchedulerError::BindingMismatch)));
            assert_eq!(scheduler.stats().active_workers, 0);
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
            assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
            assert_eq!(
                WorkerInbox::new(store, binding.journal)
                    .reconnect()
                    .await
                    .expect("intended durable work retained")
                    .pending_inputs()
                    .count(),
                1
            );
        }
    });
}

#[test]
fn stopping_or_closing_a_running_scope_cancels_its_stream_before_releasing_the_permit() {
    block_on(async {
        for close in [false, true] {
            let clock = Arc::new(FixedClock::new());
            let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
            let (source, binding) = Source::registered(7, true, clock, store.clone()).await;
            enqueue(store.clone(), &binding, "pending").await;
            let scheduler = Scheduler::new(bounds(1, 1, 32, 1));
            let scope = scheduler
                .register(binding, store, source.clone())
                .expect("host registration");
            scheduler.rescan().await.expect("ready scope");
            let worker = scheduler.next().await.expect("host activation").expect("ready worker");
            let mut running = Box::pin(worker.run());
            assert!(
                running
                    .as_mut()
                    .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                    .is_pending()
            );
            assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 1);
            assert_eq!(scheduler.stats().active_workers, 1);
            if close {
                scheduler.close(&scope).expect("explicit host close");
            } else {
                scheduler.stop(&scope).expect("explicit host stop");
            }
            assert_eq!(scheduler.stats().active_workers, 1);
            assert_eq!(running.await.expect("confirmed engine stop"), Settlement::EngineStopped);
            assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
            assert_eq!(scheduler.stats().active_workers, 0);
            assert_eq!(scheduler.stats().hint_bytes, 0);
            assert!(matches!(
                scheduler.notify(&scope, input("late-callback")),
                Err(SchedulerError::Stopped | SchedulerError::Closed)
            ));
            assert!(scheduler.next().await.expect("no implicit restart").is_none());
        }
    });
}

#[test]
fn a_reconstructed_host_adapter_uses_current_claims_and_fences_the_prior_worker() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (source, binding) = Source::registered(8, true, clock, store.clone()).await;
        enqueue(store.clone(), &binding, "accepted-before-notification").await;
        let before_restart = Scheduler::new(bounds(1, 1, 32, 1));
        before_restart
            .register(binding.clone(), store.clone(), source.clone())
            .expect("first host registration");
        drop(before_restart);
        assert_eq!(source.activations.get(), 0);

        let first_host = Scheduler::new(bounds(1, 1, 32, 1));
        first_host
            .register(binding.clone(), store.clone(), source.clone())
            .expect("reconstructed trusted registration");
        first_host.rescan().await.expect("lost notification recovered");
        let first = first_host
            .next()
            .await
            .expect("first host claim")
            .expect("ready durable work");
        let mut old_run = Box::pin(first.run());
        assert!(
            old_run
                .as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                .is_pending()
        );
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(first_host.stats().active_workers, 1);
        let successor_host = Scheduler::new(bounds(1, 1, 32, 1));
        successor_host
            .register(binding, store, source.clone())
            .expect("successor trusted registration");
        successor_host.rescan().await.expect("retained open work");
        source.model.hold.store(false, Ordering::SeqCst);
        let successor = successor_host
            .next()
            .await
            .expect("host supplies the observed predecessor")
            .expect("successor work");
        assert!(matches!(
            old_run.await,
            Err(SchedulerError::Worker(WorkerError::Handoff(
                trogonai_harness_host::handoff::HandoffError::Fenced
            )))
        ));
        assert_eq!(first_host.stats().active_workers, 0);
        assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(
            successor.run().await.expect("successor real turn"),
            Settlement::Completed
        );
        assert_eq!(successor_host.stats().active_workers, 0);
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 2);
        assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn registration_capacity_refuses_unregistered_work_and_closed_slots_remain_bounded() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first, first_binding) = Source::registered(10, false, clock.clone(), store.clone()).await;
        let (second, second_binding) = Source::registered(11, false, clock.clone(), store.clone()).await;
        let (overflow, overflow_binding) = Source::registered(12, false, clock, store.clone()).await;
        for binding in [&first_binding, &second_binding, &overflow_binding] {
            enqueue(store.clone(), binding, "retained").await;
        }
        let scheduler = Scheduler::new(bounds(2, 2, 32, 1));
        let first_scope = scheduler
            .register(first_binding.clone(), store.clone(), first.clone())
            .expect("first exact registration slot");
        scheduler
            .register(second_binding.clone(), store.clone(), second.clone())
            .expect("last exact registration slot");
        assert!(matches!(
            scheduler.register(first_binding.clone(), store.clone(), first.clone()),
            Err(SchedulerError::DuplicateBinding)
        ));
        assert!(matches!(
            scheduler.register(overflow_binding.clone(), store.clone(), overflow.clone()),
            Err(SchedulerError::Capacity(CapacityKind::RegisteredScopes))
        ));
        scheduler
            .close(&first_scope)
            .expect("retain a bounded closed scope tombstone");
        assert!(matches!(
            scheduler.register(overflow_binding.clone(), store.clone(), overflow.clone()),
            Err(SchedulerError::Capacity(CapacityKind::RegisteredScopes))
        ));
        assert_eq!(scheduler.stats().registered_scopes, 2);
        assert_eq!(
            scheduler
                .rescan()
                .await
                .expect("discover only eligible registration")
                .queued_scopes,
            1
        );
        for source in [&first, &second, &overflow] {
            assert_eq!(source.activations.get(), 0);
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
        }
        let worker = scheduler
            .next()
            .await
            .expect("admitted registration")
            .expect("only second scope ready");
        assert_eq!(worker.binding(), &second_binding);
        assert_eq!(worker.run().await.expect("real registered turn"), Settlement::Completed);
        assert!(
            scheduler
                .next()
                .await
                .expect("unregistered work cannot activate")
                .is_none()
        );
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 1);
        for (source, binding) in [(&first, &first_binding), (&overflow, &overflow_binding)] {
            assert_eq!(source.activations.get(), 0);
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
            let state = WorkerInbox::new(store.clone(), binding.journal.clone())
                .reconnect()
                .await
                .expect("refused scope keeps its durable input");
            assert_eq!(state.pending_inputs().count(), 1);
            assert!(state.open_turn().is_none());
        }
    });
}

#[test]
fn exact_hint_byte_capacity_includes_active_identifiers_and_releases_only_after_real_progress() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first, first_binding) = Source::registered(13, true, clock.clone(), store.clone()).await;
        let (second, second_binding) = Source::registered(14, false, clock, store.clone()).await;
        enqueue(store.clone(), &first_binding, "abc").await;
        enqueue(store.clone(), &first_binding, "d").await;
        enqueue(store.clone(), &second_binding, "e").await;
        let scheduler = Scheduler::new(bounds(2, 2, 4, 1));
        let first_scope = scheduler
            .register(first_binding.clone(), store.clone(), first.clone())
            .expect("first host scope");
        let second_scope = scheduler
            .register(second_binding.clone(), store.clone(), second.clone())
            .expect("second host scope");
        assert_eq!(
            scheduler.notify(&first_scope, input("abc")).expect("three bytes"),
            HintDisposition::Queued
        );
        assert_eq!(
            scheduler
                .notify(&first_scope, input("abc"))
                .expect("duplicate bytes are not retained again"),
            HintDisposition::Duplicate
        );
        let worker = scheduler.next().await.expect("first activation").expect("ready worker");
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 0);
        let mut running = Box::pin(worker.run());
        assert!(
            running
                .as_mut()
                .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                .is_pending()
        );
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 1);
        assert_eq!(
            scheduler.notify(&first_scope, input("abc")).expect("active duplicate"),
            HintDisposition::Duplicate
        );
        assert_eq!(
            scheduler
                .notify(&first_scope, input("d"))
                .expect("exact remaining byte"),
            HintDisposition::Queued
        );
        assert_eq!(scheduler.stats().hint_bytes, 4);
        assert_eq!(
            scheduler
                .notify(&second_scope, input("e"))
                .expect("active bytes still count"),
            HintDisposition::Deferred(CapacityKind::HintBytes)
        );
        let untouched = WorkerInbox::new(store.clone(), second_binding.journal.clone())
            .reconnect()
            .await
            .expect("refused hint does not acknowledge input");
        assert_eq!(
            untouched
                .pending_inputs()
                .next()
                .expect("durable sparse input")
                .input
                .id,
            input("e")
        );
        assert_eq!(second.activations.get(), 0);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 0);
        drop(running);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(scheduler.stats().hint_bytes, 4);
        assert_eq!(
            scheduler
                .notify(&second_scope, input("e"))
                .expect("dropped active hints remain bounded"),
            HintDisposition::Deferred(CapacityKind::HintBytes)
        );
        first.model.hold.store(false, Ordering::SeqCst);
        let retry = scheduler
            .next()
            .await
            .expect("restored hint activation")
            .expect("recover dropped stream");
        assert_eq!(retry.binding(), &first_binding);
        assert_eq!(retry.run().await.expect("actual recovery"), Settlement::Completed);
        assert_eq!(scheduler.stats().hint_bytes, 0);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 2);
        assert_eq!(
            scheduler
                .notify(&second_scope, input("e"))
                .expect("freed byte capacity"),
            HintDisposition::Queued
        );
        let sparse = scheduler
            .next()
            .await
            .expect("sparse activation")
            .expect("sparse input retained");
        assert_eq!(sparse.binding(), &second_binding);
        assert_eq!(sparse.run().await.expect("real sparse progress"), Settlement::Completed);
        scheduler.rescan().await.expect("durable remaining first input");
        let remaining = scheduler
            .next()
            .await
            .expect("remaining activation")
            .expect("remaining durable input");
        assert_eq!(remaining.binding(), &first_binding);
        assert_eq!(
            remaining.run().await.expect("complete remaining input"),
            Settlement::Completed
        );
        for binding in [&first_binding, &second_binding] {
            let state = WorkerInbox::new(store.clone(), binding.journal.clone())
                .reconnect()
                .await
                .expect("all accepted inputs accounted for");
            assert_eq!(state.pending_inputs().count(), 0);
            assert!(state.open_turn().is_none());
        }
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 3);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(scheduler.stats().active_workers, 0);
        assert_eq!(scheduler.stats().hint_bytes, 0);
    });
}

#[test]
fn dropping_activation_before_or_after_claim_acknowledgement_restores_capacity_and_exact_work() {
    block_on(async {
        for pause in [ActivationPause::BeforeClaim, ActivationPause::AfterClaim] {
            let clock = Arc::new(FixedClock::new());
            let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
            let (source, binding) = Source::registered(15, false, clock, store.clone()).await;
            enqueue(store.clone(), &binding, "work").await;
            let scheduler = Scheduler::new(bounds(1, 1, 4, 1));
            let scope = scheduler
                .register(binding.clone(), store.clone(), source.clone())
                .expect("trusted scope");
            scheduler.notify(&scope, input("work")).expect("exact byte capacity");
            source.pause.set(pause);
            let mut activation = Box::pin(scheduler.next());
            assert!(
                activation
                    .as_mut()
                    .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                    .is_pending()
            );
            assert_eq!(scheduler.stats().active_workers, 1);
            assert_eq!(scheduler.stats().hint_bytes, 4);
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
            assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
            let uncertain = source.last_claim.borrow().clone();
            assert_eq!(uncertain.is_some(), pause == ActivationPause::AfterClaim);
            if let Some(claim) = &uncertain {
                assert_eq!(store.check(claim), Ok(()));
                assert_eq!(store.settlement(claim).await.expect("no execution receipt"), None);
            }
            drop(activation);
            assert_eq!(scheduler.stats().active_workers, 0);
            assert_eq!(scheduler.stats().ready_scopes, 1);
            assert_eq!(scheduler.stats().hint_bytes, 4);
            let state = WorkerInbox::new(store.clone(), binding.journal.clone())
                .reconnect()
                .await
                .expect("activation cancellation cannot consume work");
            assert_eq!(state.pending_inputs().count(), 1);
            assert!(state.open_turn().is_none());
            source.pause.set(ActivationPause::None);
            let worker = scheduler
                .next()
                .await
                .expect("retry activation")
                .expect("restored ready scope");
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
            let receipt = source.last_claim.borrow().clone().expect("confirmed host receipt");
            if let Some(uncertain) = uncertain {
                assert_eq!(
                    receipt, uncertain,
                    "uncertain acquisition retries the exact host invocation"
                );
            }
            assert_eq!(
                worker.run().await.expect("real acknowledged worker"),
                Settlement::Completed
            );
            assert_eq!(
                store.settlement(&receipt).await.expect("one terminal receipt"),
                Some(Settlement::Completed)
            );
            let state = WorkerInbox::new(store.clone(), binding.journal)
                .reconnect()
                .await
                .expect("exact durable progress");
            assert_eq!(state.pending_inputs().count(), 0);
            assert!(state.open_turn().is_none());
            assert_eq!(source.activations.get(), 2);
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 1);
            assert_eq!(scheduler.stats().active_workers, 0);
            assert_eq!(scheduler.stats().hint_bytes, 0);
        }
    });
}

#[test]
fn stop_or_close_during_claim_acquisition_never_runs_or_restarts_the_durable_work() {
    block_on(async {
        for pause in [ActivationPause::BeforeClaim, ActivationPause::AfterClaim] {
            for close in [false, true] {
                let clock = Arc::new(FixedClock::new());
                let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
                let (source, binding) = Source::registered(16, false, clock, store.clone()).await;
                enqueue(store.clone(), &binding, "work").await;
                let scheduler = Scheduler::new(bounds(1, 1, 4, 1));
                let scope = scheduler
                    .register(binding.clone(), store.clone(), source.clone())
                    .expect("trusted scope");
                scheduler.notify(&scope, input("work")).expect("ready input");
                source.pause.set(pause);
                let mut activation = Box::pin(scheduler.next());
                assert!(
                    activation
                        .as_mut()
                        .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                        .is_pending()
                );
                if close {
                    scheduler.close(&scope).expect("explicit close");
                } else {
                    scheduler.stop(&scope).expect("explicit stop");
                }
                assert_eq!(scheduler.stats().active_workers, 1);
                let result = activation.await;
                if close {
                    assert!(matches!(result, Err(SchedulerError::Closed)));
                } else {
                    assert!(matches!(result, Err(SchedulerError::Stopped)));
                }
                assert_eq!(scheduler.stats().active_workers, 0);
                assert_eq!(scheduler.stats().hint_bytes, 0);
                scheduler.rescan().await.expect("stopped work remains ineligible");
                assert!(scheduler.next().await.expect("no implicit restart").is_none());
                assert_eq!(source.activations.get(), 1);
                assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
                assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
                let state = WorkerInbox::new(store.clone(), binding.journal)
                    .reconnect()
                    .await
                    .expect("durable work remains untouched");
                assert_eq!(state.pending_inputs().count(), 1);
                assert!(state.open_turn().is_none());
            }
        }
    });
}

#[test]
fn continuously_notified_noisy_work_cannot_starve_sparse_durable_scopes_under_ready_pressure() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (noisy, noisy_binding) = Source::registered(17, false, clock.clone(), store.clone()).await;
        let (sparse, sparse_binding) = Source::registered(18, false, clock.clone(), store.clone()).await;
        let (other, other_binding) = Source::registered(19, false, clock, store.clone()).await;
        enqueue(store.clone(), &noisy_binding, "noisy-0").await;
        enqueue(store.clone(), &sparse_binding, "sparse").await;
        enqueue(store.clone(), &other_binding, "other").await;
        let scheduler = Scheduler::new(bounds(3, 1, 128, 1));
        let noisy_scope = scheduler
            .register(noisy_binding.clone(), store.clone(), noisy.clone())
            .expect("noisy registration");
        let sparse_scope = scheduler
            .register(sparse_binding.clone(), store.clone(), sparse.clone())
            .expect("sparse registration");
        let other_scope = scheduler
            .register(other_binding.clone(), store.clone(), other.clone())
            .expect("other registration");
        assert_eq!(
            scheduler
                .notify(&noisy_scope, input("noisy-0"))
                .expect("first ready slot"),
            HintDisposition::Queued
        );
        for (scope, id) in [(&sparse_scope, "sparse"), (&other_scope, "other")] {
            assert_eq!(
                scheduler.notify(scope, input(id)).expect("pressure is scheduling only"),
                HintDisposition::Deferred(CapacityKind::ReadyScopes)
            );
        }
        scheduler.rescan().await.expect("discover all durable eligible scopes");
        for source in [&noisy, &sparse, &other] {
            assert_eq!(source.activations.get(), 0);
            assert_eq!(source.model.requests.load(Ordering::SeqCst), 0);
        }
        let mut sequence = Vec::new();
        let mut noisy_inputs = 1;
        for _ in 0..6 {
            let worker = scheduler
                .next()
                .await
                .expect("bounded scheduler activation")
                .expect("durable ready work");
            let label = if worker.binding() == &noisy_binding {
                "noisy"
            } else if worker.binding() == &sparse_binding {
                "sparse"
            } else {
                assert_eq!(worker.binding(), &other_binding);
                "other"
            };
            sequence.push(label);
            if label == "noisy" {
                let next = format!("noisy-{noisy_inputs}");
                enqueue(store.clone(), &noisy_binding, &next).await;
                assert_eq!(
                    scheduler
                        .notify(&noisy_scope, input(&next))
                        .expect("noisy producer while worker active"),
                    HintDisposition::Queued
                );
                noisy_inputs += 1;
            }
            assert_eq!(
                worker.run().await.expect("actual worker progress"),
                Settlement::Completed
            );
            assert_eq!(scheduler.stats().active_workers, 0);
            scheduler
                .rescan()
                .await
                .expect("sparse readiness is repeatedly rediscovered");
        }
        println!(
            "{}",
            serde_json::json!({"scenario":"noisy-sparse-ready-pressure","registered_scopes":3,"ready_capacity":1,"active_capacity":1,"service_sequence":sequence,"provider_requests":{"noisy":noisy.model.requests.load(Ordering::SeqCst),"sparse":sparse.model.requests.load(Ordering::SeqCst),"other":other.model.requests.load(Ordering::SeqCst)}})
        );
        for (source, binding, label) in [(&sparse, &sparse_binding, "sparse"), (&other, &other_binding, "other")] {
            let state = WorkerInbox::new(store.clone(), binding.journal.clone())
                .reconnect()
                .await
                .expect("sparse durable accounting");
            assert_eq!(
                source.model.requests.load(Ordering::SeqCst),
                1,
                "{label} must make real progress within six services across three eligible scopes; observed {sequence:?}"
            );
            assert_eq!(state.pending_inputs().count(), 0);
            assert!(state.open_turn().is_none());
        }
        assert!(
            sequence
                .iter()
                .position(|label| *label == "sparse")
                .expect("sparse served")
                < 6
        );
        assert!(
            sequence
                .iter()
                .position(|label| *label == "other")
                .expect("other served")
                < 6
        );
        let state = WorkerInbox::new(store, noisy_binding.journal)
            .reconnect()
            .await
            .expect("noisy accepted work accounted for");
        assert_eq!(state.pending_inputs().count(), 1);
        assert_eq!(noisy.model.requests.load(Ordering::SeqCst), noisy_inputs - 1);
    });
}
