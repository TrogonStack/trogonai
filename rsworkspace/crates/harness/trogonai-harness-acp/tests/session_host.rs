#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Session-host ownership through real durable inbox, scheduler and runtime seams.

#[path = "support/session_host_runtime.rs"]
mod runtime;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_acp::durable_event_replay::ReplayLimit;
use trogonai_harness_acp::session_host::{SessionCompletion, SessionHost, SessionHostError};
use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerInbox, WorkerSession};
use trogonai_harness_acp::worker_scheduler::{
    CapacityKind, HintDisposition, SchedulerBounds, SchedulerError, SchedulerStats, WorkerActivationSource,
    WorkerBinding,
};
use trogonai_harness_agent::portable_journal::JournalInputId;
use trogonai_harness_host::handoff::{ClaimRequest, RecoveryLimit, Settlement, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore, OfflineTransport};
use trogonai_harness_output::session_event::SessionEvent;
use trogonai_harness_types::UnixMillis;

type Host = SessionHost<OfflineTransport>;

struct Source {
    model: Arc<runtime::ScriptedModel>,
    clock: Arc<FixedClock>,
    store: Arc<MemoryJournalStore>,
    identity: usize,
    activations: Cell<usize>,
    predecessor: Cell<Option<JournalEpoch>>,
    activation_held: Cell<bool>,
    activation_waker: RefCell<Option<Waker>>,
}

impl Source {
    async fn registered(
        identity: usize,
        hold_stream: bool,
        hold_activation: bool,
        clock: Arc<FixedClock>,
        store: Arc<MemoryJournalStore>,
    ) -> (Rc<Self>, WorkerBinding) {
        let model = Arc::new(runtime::ScriptedModel::default());
        model.hold.store(hold_stream, Ordering::SeqCst);
        let established = runtime::runtime(model.clone(), clock.clone(), identity)
            .await
            .expect("host-established canonical session");
        let binding = WorkerBinding {
            session: established.id().clone(),
            journal: JournalId::new(format!("host-session-{identity}")).expect("fixture journal identity"),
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
                activation_held: Cell::new(hold_activation),
                activation_waker: RefCell::new(None),
            }),
            binding,
        )
    }

    fn release_activation(&self) {
        self.activation_held.set(false);
        if let Some(waker) = self.activation_waker.borrow_mut().take() {
            waker.wake();
        }
    }
}

#[async_trait(?Send)]
impl WorkerActivationSource<OfflineTransport> for Source {
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
        self.activations.set(self.activations.get() + 1);
        futures_util::future::poll_fn(|cx| {
            if self.activation_held.get() {
                self.activation_waker.replace(Some(cx.waker().clone()));
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
        let runtime = runtime::runtime(self.model.clone(), self.clock.clone(), self.identity)
            .await
            .map_err(WorkerError::Admission)?;
        if runtime.id() != &binding.session {
            return Err(WorkerError::Admission("host binding mismatch".to_owned()));
        }
        let worker = WorkerSession::claim(
            runtime,
            self.store.clone(),
            ClaimRequest {
                journal_id: binding.journal.clone(),
                worker: WorkerId::new(format!("host-activation-{}-{}", self.identity, self.activations.get()))?,
                predecessor: self.predecessor.get(),
                deadline: UnixMillis::new(60_000),
                recovery_limit: RecoveryLimit::default(),
            },
        )
        .await?;
        self.predecessor.set(Some(worker.claim_receipt().epoch()));
        Ok(worker)
    }
}

fn bounds() -> SchedulerBounds {
    SchedulerBounds {
        registered_scopes: NonZeroUsize::new(2).unwrap(),
        ready_scopes: NonZeroUsize::new(2).unwrap(),
        hint_bytes: NonZeroUsize::new(64).unwrap(),
        active_workers: NonZeroUsize::new(2).unwrap(),
    }
}

fn input(value: &str) -> JournalInputId {
    JournalInputId::new(value).expect("fixture input identity")
}

fn drive_until_pending(host: &mut Host, reached: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut drive = std::pin::pin!(host.drive_next());
    loop {
        let result = drive
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()));
        assert!(result.is_pending(), "held work must remain pending: {result:?}");
        if reached() {
            return;
        }
        assert!(Instant::now() < deadline, "host must reach the admitted boundary");
        std::thread::yield_now();
    }
}

fn next_completion(host: &mut Host) -> SessionCompletion {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut drive = std::pin::pin!(host.drive_next());
    loop {
        match drive
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
        {
            Poll::Ready(result) => {
                return result
                    .expect("host-driven worker settlement")
                    .expect("one admitted session must settle");
            }
            Poll::Pending => {
                assert!(Instant::now() < deadline, "ready session must make progress");
                std::thread::yield_now();
            }
        }
    }
}

#[test]
fn detached_clients_and_cancelled_driver_waits_do_not_own_running_sessions() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first, first_binding) = Source::registered(1, true, false, clock.clone(), store.clone()).await;
        let (second, second_binding) = Source::registered(2, false, false, clock, store.clone()).await;
        let mut host = Host::new(bounds());
        let first_client = host
            .register(first_binding.clone(), store.clone(), first.clone())
            .expect("host accepts trusted first registration without opening a worker");
        let second_client = host
            .register(second_binding.clone(), store, second.clone())
            .expect("host accepts trusted second registration without opening a worker");
        assert_eq!(first.activations.get(), 0);
        assert_eq!(second.activations.get(), 0);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 0);

        let first_input = first_client
            .enqueue(input("first-prompt"), "continue after the client leaves", &[])
            .await
            .expect("durably accepted first prompt");
        assert_eq!(first_input.input, input("first-prompt"));
        first_input.scheduling.expect("first ready hint");
        drive_until_pending(&mut host, || first.model.requests.load(Ordering::SeqCst) == 1);
        assert_eq!(host.stats().active_workers, 1);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 1);
        assert_eq!(first.activations.get(), 1);

        second_client
            .enqueue(input("second-prompt"), "an unrelated session can finish", &[])
            .await
            .expect("durably accepted unrelated prompt")
            .scheduling
            .expect("unrelated ready hint");
        drop(first_client);
        drop(second_client);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 1);

        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, second_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(host.stats().active_workers, 1);
        assert_eq!(first.activations.get(), 1);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 1);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 1);

        first.model.release();
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, first_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(host.stats().active_workers, 0);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(first.activations.get(), 1);

        let client = host.attach(&first_binding.session).expect("reattach the same session");
        assert_eq!(client.session_id(), &first_binding.session);
        let history = client.reconnect().await.expect("read acknowledged history");
        assert_eq!(history.history().len(), 1);
        assert_eq!(history.pending_inputs().count(), 0);
        let page = client
            .events_after(None, ReplayLimit::default())
            .await
            .expect("replay without activating work");
        assert_eq!(
            page.events
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::TurnFinished { .. }))
                .count(),
            1
        );
        assert!(
            client
                .events_after(Some(&page.cursor), ReplayLimit::default())
                .await
                .expect("reconnect at the acknowledged tail")
                .events
                .is_empty()
        );
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 1);
        assert!(host.drive_next().await.expect("idle host").is_none());
        host.shutdown().await.expect("settled host shutdown");
    });
}

#[test]
fn cancelled_driver_waits_preserve_pending_activation_and_unrelated_progress() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first, first_binding) = Source::registered(1, false, true, clock.clone(), store.clone()).await;
        let (second, second_binding) = Source::registered(2, false, false, clock, store.clone()).await;
        let mut host = Host::new(bounds());
        let first_client = host
            .register(first_binding.clone(), store.clone(), first.clone())
            .expect("host accepts trusted first registration without opening a worker");
        let second_client = host
            .register(second_binding.clone(), store, second.clone())
            .expect("host accepts trusted second registration without opening a worker");
        first_client
            .enqueue(input("first-prompt"), "wait for admission", &[])
            .await
            .expect("durable input survives a pending activation");
        drive_until_pending(&mut host, || first.activations.get() == 1);
        assert_eq!(host.stats().active_workers, 1);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 0);

        second_client
            .enqueue(input("second-prompt"), "finish independently", &[])
            .await
            .expect("durably accepted unrelated prompt");
        drop(first_client);
        drop(second_client);
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, second_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(first.activations.get(), 1, "pending activation is retained");
        assert_eq!(host.stats().active_workers, 1);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 0);

        first.release_activation();
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, first_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(first.activations.get(), 1);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(host.stats().active_workers, 0);
        host.shutdown().await.expect("settled host shutdown");
    });
}

#[test]
fn deferred_ready_hints_preserve_durable_inputs_under_worker_capacity() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first, first_binding) = Source::registered(1, true, false, clock.clone(), store.clone()).await;
        let (second, second_binding) = Source::registered(2, false, false, clock, store.clone()).await;
        let mut capacity = bounds();
        capacity.ready_scopes = NonZeroUsize::new(1).unwrap();
        capacity.active_workers = NonZeroUsize::new(1).unwrap();
        let mut host = Host::new(capacity);
        let first_client = host
            .register(first_binding.clone(), store.clone(), first.clone())
            .expect("first trusted registration");
        let second_client = host
            .register(second_binding.clone(), store, second.clone())
            .expect("second trusted registration");
        let first_accepted = first_client
            .enqueue(input("first-capacity"), "hold the only worker", &[])
            .await
            .expect("durably accepted first input");
        assert_eq!(first_accepted.input, input("first-capacity"));
        assert_eq!(
            first_accepted.scheduling.expect("first hint disposition"),
            HintDisposition::Queued
        );
        let second_accepted = second_client
            .enqueue(input("second-capacity"), "retain deferred work", &[])
            .await
            .expect("ready capacity cannot revoke a durable acknowledgement");
        assert_eq!(second_accepted.input, input("second-capacity"));
        assert_eq!(
            second_accepted.scheduling.expect("deferred hint disposition"),
            HintDisposition::Deferred(CapacityKind::ReadyScopes)
        );
        assert_eq!(host.stats().active_workers, 0);
        assert_eq!(host.stats().ready_scopes, 1);
        let pending = second_client.reconnect().await.expect("deferred durable input");
        assert_eq!(pending.pending_inputs().count(), 1);
        assert_eq!(
            pending.pending_inputs().next().unwrap().input.id,
            input("second-capacity")
        );

        drive_until_pending(&mut host, || first.model.requests.load(Ordering::SeqCst) == 1);
        assert_eq!(host.stats().active_workers, 1);
        assert!(host.stats().ready_scopes <= 1);
        assert!(host.stats().hint_bytes <= 64);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 1);
        assert_eq!(second.activations.get(), 0);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 0);
        host.rescan().await.expect("rediscover durable deferred input");
        assert_eq!(host.stats().ready_scopes, 1);
        assert_eq!(host.stats().active_workers, 1);
        assert!(host.stats().hint_bytes <= 64);
        assert_eq!(second.activations.get(), 0);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(
            second_client
                .reconnect()
                .await
                .expect("rescan preserves accepted input")
                .pending_inputs()
                .count(),
            1
        );

        first.model.release();
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, first_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert!(host.stats().active_workers <= 1);
        assert!(host.stats().ready_scopes <= 1);
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, second_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(host.stats().active_workers, 0);
        assert_eq!(host.stats().ready_scopes, 0);
        assert_eq!(first.activations.get(), 1);
        assert_eq!(second.activations.get(), 1);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(second.model.live_streams.load(Ordering::SeqCst), 0);
        let history = second_client.reconnect().await.expect("deferred work completed");
        assert_eq!(history.history().len(), 1);
        assert_eq!(history.pending_inputs().count(), 0);
        assert!(host.drive_next().await.expect("no duplicate durable work").is_none());
        host.shutdown().await.expect("settled host shutdown");
    });
}

#[test]
fn durable_retries_and_conflicts_preserve_input_and_later_work_uses_a_fresh_claim() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (source, binding) = Source::registered(1, false, false, clock, store.clone()).await;
        let mut host = Host::new(bounds());
        let client = host
            .register(binding.clone(), store, source.clone())
            .expect("trusted canonical session");
        let accepted = client
            .enqueue(input("deduplicated"), "the original input", &[])
            .await
            .expect("first durable acknowledgement");
        let retry = client
            .enqueue(input("deduplicated"), "the original input", &[])
            .await
            .expect("exact retry retains durable acknowledgement");
        assert_eq!(accepted.input, retry.input);
        assert!(
            client
                .enqueue(input("deduplicated"), "a conflicting replacement", &[])
                .await
                .is_err(),
            "the same input identity cannot replace its accepted payload"
        );
        let pending = client.reconnect().await.expect("original durable input");
        assert_eq!(pending.pending_inputs().count(), 1);
        let original = &pending.pending_inputs().next().unwrap().input;
        assert_eq!(original.id, input("deduplicated"));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&original.text).unwrap(),
            serde_json::json!([{"type": "text", "text": "the original input"}])
        );
        assert_eq!(source.activations.get(), 0);

        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(source.activations.get(), 1);
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(host.stats().active_workers, 0);
        let first_epoch = source.predecessor.get().expect("first successful claim");
        let history = client.reconnect().await.expect("one completed original input");
        assert_eq!(history.history().len(), 1);
        assert_eq!(history.pending_inputs().count(), 0);

        client
            .enqueue(input("later-input"), "continue the same canonical session", &[])
            .await
            .expect("later durable acknowledgement");
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(source.activations.get(), 2);
        assert_ne!(source.predecessor.get().expect("fresh successful claim"), first_epoch);
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 2);
        assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(host.stats().active_workers, 0);
        let history = client.reconnect().await.expect("two completed inputs");
        assert_eq!(history.history().len(), 2);
        assert_eq!(history.pending_inputs().count(), 0);
        let page = client
            .events_after(None, ReplayLimit::default())
            .await
            .expect("replay completed turns");
        assert_eq!(
            page.events
                .iter()
                .filter(|event| matches!(event.event, SessionEvent::TurnFinished { .. }))
                .count(),
            2
        );
        host.rescan().await.expect("no accepted input left behind");
        assert!(host.drive_next().await.expect("no duplicate execution").is_none());
        assert_eq!(source.activations.get(), 2);
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 2);
        host.shutdown().await.expect("settled host shutdown");
    });
}

#[test]
fn a_ready_notification_wakes_a_pending_host_driver() {
    struct WakeCount(AtomicUsize);

    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (first, first_binding) = Source::registered(1, true, false, clock.clone(), store.clone()).await;
        let (second, second_binding) = Source::registered(2, false, false, clock, store.clone()).await;
        let mut host = Host::new(bounds());
        let first_client = host
            .register(first_binding.clone(), store.clone(), first.clone())
            .expect("first trusted session");
        let second_client = host
            .register(second_binding.clone(), store, second.clone())
            .expect("second trusted session");
        first_client
            .enqueue(input("held-before-notify"), "hold this session", &[])
            .await
            .expect("durable held input");
        drive_until_pending(&mut host, || first.model.requests.load(Ordering::SeqCst) == 1);
        let wake_count = Arc::new(WakeCount(AtomicUsize::new(0)));
        let waker = Waker::from(wake_count.clone());
        let mut drive = Box::pin(host.drive_next());
        assert!(drive.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        let before = wake_count.0.load(Ordering::SeqCst);
        second_client
            .enqueue(input("notify-pending-driver"), "wake the host for this input", &[])
            .await
            .expect("durably acknowledged unrelated input");
        assert!(
            wake_count.0.load(Ordering::SeqCst) > before,
            "enqueue must wake the registered driver without another host poll"
        );
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 1);
        drop(drive);

        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, second_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(second.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(first.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(first.model.live_streams.load(Ordering::SeqCst), 1);
        assert_eq!(host.stats().active_workers, 1);
        first.model.release();
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, first_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(host.stats().active_workers, 0);
        host.shutdown().await.expect("settled host shutdown");
    });
}

#[test]
fn explicit_shutdown_closes_intake_before_accepting_another_durable_input() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let (source, binding) = Source::registered(1, false, false, clock, store.clone()).await;
        let mut host = Host::new(bounds());
        let client = host
            .register(binding.clone(), store.clone(), source.clone())
            .expect("trusted session");
        client
            .enqueue(input("before-shutdown"), "complete before shutdown", &[])
            .await
            .expect("durable input while intake is open");
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        let before = client.reconnect().await.expect("completed durable history");
        assert_eq!(before.history().len(), 1);
        assert_eq!(before.pending_inputs().count(), 0);

        host.shutdown().await.expect("explicit host shutdown");
        assert!(
            client
                .enqueue(input("after-shutdown"), "must never be appended", &[])
                .await
                .is_err(),
            "a surviving client cannot reopen shutdown intake"
        );
        let after = WorkerInbox::new(store, binding.journal)
            .reconnect()
            .await
            .expect("inspect durable journal independently of closed intake");
        assert_eq!(after.history().len(), 1);
        assert_eq!(after.pending_inputs().count(), 0);
        assert_eq!(source.activations.get(), 1);
        assert_eq!(source.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(source.model.live_streams.load(Ordering::SeqCst), 0);
        assert_eq!(host.stats().active_workers, 0);
        assert_eq!(host.stats().ready_scopes, 0);
    });
}

#[test]
fn unregister_reclaims_idle_registration_without_reviving_stale_intake() {
    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let durable_store = Arc::new(store.as_ref().clone());
        let released_store = Arc::downgrade(&store);
        let (source, binding) = Source::registered(1, false, false, clock.clone(), store.clone()).await;
        let released_source = Rc::downgrade(&source);
        let model = source.model.clone();
        let mut capacity = bounds();
        capacity.registered_scopes = NonZeroUsize::new(1).unwrap();
        capacity.ready_scopes = NonZeroUsize::new(1).unwrap();
        capacity.active_workers = NonZeroUsize::new(1).unwrap();
        let mut host = Host::new(capacity);
        let obsolete = host
            .register(binding.clone(), store.clone(), source.clone())
            .expect("trusted registration fits the single session slot");
        obsolete
            .enqueue(
                input("completed-before-release"),
                "read the workspace instructions",
                &[],
            )
            .await
            .expect("durably accepted initial work")
            .scheduling
            .expect("initial ready hint");
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(source.activations.get(), 1);
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(model.live_streams.load(Ordering::SeqCst), 0);

        obsolete
            .enqueue(input("pending-before-release"), "continue the same session", &[])
            .await
            .expect("durably accepted pending work")
            .scheduling
            .expect("pending work has a retained ready hint");
        let before = obsolete.reconnect().await.expect("committed history and pending input");
        assert_eq!(before.history().len(), 1);
        assert_eq!(before.pending_inputs().count(), 1);
        assert_eq!(
            before.pending_inputs().next().unwrap().input.id,
            input("pending-before-release")
        );
        assert_eq!(host.stats().registered_scopes, 1);
        assert_eq!(host.stats().ready_scopes, 1);
        assert!(host.stats().hint_bytes > 0);
        assert_eq!(host.stats().active_workers, 0);
        drop(source);
        drop(store);

        host.unregister(&binding.session)
            .expect("trusted removal admits a quiescent registration");
        assert_eq!(
            host.stats(),
            SchedulerStats::default(),
            "unregister must reclaim registration, readiness, hints and worker capacity"
        );
        assert!(
            released_source.upgrade().is_none(),
            "unregister must release the host-owned activation source"
        );
        assert!(
            released_store.upgrade().is_none(),
            "surviving stale clients must not retain the registration's store handle"
        );
        assert!(matches!(
            host.attach(&binding.session),
            Err(SessionHostError::Unregistered)
        ));
        assert!(matches!(
            obsolete
                .enqueue(input("stale-after-release"), "must not enter the journal", &[])
                .await,
            Err(SessionHostError::Unregistered)
        ));
        let after_release = WorkerInbox::new(durable_store.clone(), binding.journal.clone())
            .reconnect()
            .await
            .expect("durable state outlives its registration");
        assert_eq!(
            after_release, before,
            "removal and stale intake must not change durable state"
        );

        let (replacement_source, replacement_binding) =
            Source::registered(1, false, false, clock, durable_store.clone()).await;
        assert_eq!(
            replacement_binding, binding,
            "the fixture recreates the same canonical identity"
        );
        let replacement = host
            .register(replacement_binding, durable_store.clone(), replacement_source.clone())
            .expect("the released single session slot can admit the same canonical identity");
        assert_eq!(host.stats().registered_scopes, 1);
        assert_eq!(replacement.reconnect().await.expect("retained durable state"), before);
        assert!(matches!(
            obsolete
                .enqueue(input("stale-after-rebind"), "must not borrow new authority", &[])
                .await,
            Err(SessionHostError::Unregistered)
        ));
        let after_rebind = WorkerInbox::new(durable_store.clone(), binding.journal.clone())
            .reconnect()
            .await
            .expect("inspect after stale intake against a replacement");
        assert_eq!(after_rebind, before, "a replacement cannot revive the old client");
        assert_eq!(replacement_source.activations.get(), 0);
        assert_eq!(replacement_source.model.requests.load(Ordering::SeqCst), 0);
        replacement
            .enqueue(
                input("accepted-after-rebind"),
                "continue through the new registration",
                &[],
            )
            .await
            .expect("current client retains independent intake authority")
            .scheduling
            .expect("current ready hint");
        let retained = WorkerInbox::new(durable_store, binding.journal)
            .reconnect()
            .await
            .expect("both pending inputs remain durable");
        assert_eq!(retained.history(), before.history());
        assert_eq!(
            retained
                .pending_inputs()
                .map(|entry| entry.input.id.clone())
                .collect::<Vec<_>>(),
            vec![input("pending-before-release"), input("accepted-after-rebind")]
        );
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(replacement_source.activations.get(), 0);
        host.shutdown()
            .await
            .expect("idle replacement shuts down without consuming its inbox");
    });
}

#[test]
fn unregister_reports_busy_until_activation_and_running_worker_release_their_lease() {
    struct ReturnedWorkerGate {
        source: Rc<Source>,
        returned: Cell<bool>,
        held: Cell<bool>,
        waker: RefCell<Option<Waker>>,
    }

    impl ReturnedWorkerGate {
        fn release(&self) {
            self.held.set(false);
            if let Some(waker) = self.waker.borrow_mut().take() {
                waker.wake();
            }
        }
    }

    #[async_trait(?Send)]
    impl WorkerActivationSource<OfflineTransport> for ReturnedWorkerGate {
        async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
            let worker = self.source.activate(binding).await?;
            self.returned.set(true);
            futures_util::future::poll_fn(|cx| {
                if self.held.get() {
                    self.waker.replace(Some(cx.waker().clone()));
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
            Ok(worker)
        }
    }

    async fn assert_busy(
        host: &Host,
        binding: &WorkerBinding,
        durable: &Arc<MemoryJournalStore>,
        source: &std::rc::Weak<ReturnedWorkerGate>,
        store: &std::sync::Weak<MemoryJournalStore>,
        phase: &str,
    ) {
        let inbox = WorkerInbox::new(durable.clone(), binding.journal.clone());
        let before = inbox.reconnect().await.expect("observe retained work");
        let accounting = host.stats();
        assert_eq!(accounting.active_workers, 1);
        assert!(source.upgrade().is_some(), "host retains its activation source");
        assert!(store.upgrade().is_some(), "host retains its supplied store handle");
        let result = host.unregister(&binding.session);
        assert!(
            matches!(&result, Err(SessionHostError::Scheduler(SchedulerError::Busy))),
            "retained {phase} must return typed Busy: {result:?}"
        );
        assert_eq!(
            host.stats(),
            accounting,
            "busy refusal preserves all scheduler accounting"
        );
        assert!(
            host.attach(&binding.session).is_ok(),
            "busy refusal retains client membership"
        );
        assert!(source.upgrade().is_some(), "busy refusal retains its activation source");
        assert!(
            store.upgrade().is_some(),
            "busy refusal retains its supplied store handle"
        );
        assert_eq!(
            inbox.reconnect().await.expect("observe work after refusal"),
            before,
            "busy refusal cannot change durable work"
        );
    }

    block_on(async {
        let clock = Arc::new(FixedClock::new());
        let store = Arc::new(MemoryJournalStore::with_clock(clock.clone()));
        let durable = Arc::new(store.as_ref().clone());
        let store_witness = Arc::downgrade(&store);
        let (source, binding) = Source::registered(1, true, true, clock.clone(), store.clone()).await;
        let inner_witness = Rc::downgrade(&source);
        let model = source.model.clone();
        let gate = Rc::new(ReturnedWorkerGate {
            source,
            returned: Cell::new(false),
            held: Cell::new(true),
            waker: RefCell::new(None),
        });
        let source_witness = Rc::downgrade(&gate);
        let (sibling, sibling_binding) = Source::registered(2, false, false, clock, durable.clone()).await;
        let mut host = Host::new(bounds());
        let client = host
            .register(binding.clone(), store.clone(), gate.clone())
            .expect("trusted held activation");
        let sibling_client = host
            .register(sibling_binding.clone(), durable.clone(), sibling.clone())
            .expect("independent trusted sibling");
        drop(store);
        drop(gate);
        client
            .enqueue(input("busy-active"), "finish after the lease is released", &[])
            .await
            .expect("durably accepted held input")
            .scheduling
            .expect("held input ready hint");
        drive_until_pending(&mut host, || {
            inner_witness.upgrade().expect("retained source").activations.get() == 1
        });
        assert_eq!(model.requests.load(Ordering::SeqCst), 0);
        assert!(!source_witness.upgrade().expect("retained gate").returned.get());
        sibling_client
            .enqueue(input("busy-sibling"), "finish while the first activation waits", &[])
            .await
            .expect("durably accepted sibling work")
            .scheduling
            .expect("sibling ready hint");
        assert_eq!(host.stats().ready_scopes, 1);
        assert_busy(
            &host,
            &binding,
            &durable,
            &source_witness,
            &store_witness,
            "activation before claim",
        )
        .await;
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, sibling_binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(host.stats().active_workers, 1);
        assert_eq!(sibling.activations.get(), 1);
        assert_eq!(sibling.model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(sibling.model.live_streams.load(Ordering::SeqCst), 0);
        let sibling_history = sibling_client.reconnect().await.expect("completed sibling history");
        assert_eq!(sibling_history.history().len(), 1);
        assert_eq!(sibling_history.pending_inputs().count(), 0);
        host.unregister(&sibling_binding.session)
            .expect("unrelated idle lease can be removed");
        drop(sibling);

        inner_witness.upgrade().expect("retained source").release_activation();
        drive_until_pending(&mut host, || {
            source_witness.upgrade().expect("retained gate").returned.get()
        });
        assert_eq!(model.requests.load(Ordering::SeqCst), 0);
        assert_eq!(model.live_streams.load(Ordering::SeqCst), 0);
        assert_busy(
            &host,
            &binding,
            &durable,
            &source_witness,
            &store_witness,
            "acknowledged claim awaiting activation return",
        )
        .await;

        source_witness.upgrade().expect("retained gate").release();
        drive_until_pending(&mut host, || model.requests.load(Ordering::SeqCst) == 1);
        assert_eq!(model.live_streams.load(Ordering::SeqCst), 1);
        assert_eq!(inner_witness.upgrade().expect("retained source").activations.get(), 1);
        client
            .enqueue(
                input("busy-pending"),
                "remain queued when the current turn finishes",
                &[],
            )
            .await
            .expect("durably accepted following turn")
            .scheduling
            .expect("following turn ready hint");
        assert_busy(
            &host,
            &binding,
            &durable,
            &source_witness,
            &store_witness,
            "running provider stream",
        )
        .await;
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(model.live_streams.load(Ordering::SeqCst), 1);

        model.release();
        let completed = next_completion(&mut host);
        assert_eq!(completed.binding, binding);
        assert_eq!(completed.settlement, Settlement::Completed);
        assert_eq!(host.stats().active_workers, 0);
        assert_eq!(model.requests.load(Ordering::SeqCst), 1);
        assert_eq!(model.live_streams.load(Ordering::SeqCst), 0);
        let observer = WorkerInbox::new(durable.clone(), binding.journal.clone());
        let before = observer
            .reconnect()
            .await
            .expect("completed turn and retained following input");
        assert_eq!(before.history().len(), 1);
        assert_eq!(before.pending_inputs().count(), 1);
        assert_eq!(before.pending_inputs().next().unwrap().input.id, input("busy-pending"));
        host.unregister(&binding.session)
            .expect("quiescent removal succeeds after the active lease ends");
        assert_eq!(host.stats(), SchedulerStats::default());
        assert!(source_witness.upgrade().is_none());
        assert!(inner_witness.upgrade().is_none());
        assert!(store_witness.upgrade().is_none());
        assert_eq!(
            observer.reconnect().await.expect("durable work outlives removal"),
            before
        );
        assert!(matches!(client.reconnect().await, Err(SessionHostError::Unregistered)));
        assert_eq!(
            WorkerInbox::new(durable, sibling_binding.journal)
                .reconnect()
                .await
                .expect("independent sibling history remains durable"),
            sibling_history
        );
        host.shutdown().await.expect("quiescent shutdown");
    });
}

#[path = "session_host/unregister_rescan_snapshot_tests.rs"]
mod unregister_rescan_snapshot_tests;

#[path = "session_host/unregister_reentry_tests.rs"]
mod unregister_reentry_tests;
