#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
//! Subscription intake requests bounded continuation without creating user intent.

#[path = "support/external_worker_e1_host.rs"]
mod runtime;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::num::NonZeroUsize;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_acp::durable_event_replay::ReplayLimit;
use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_acp::external_subscriptions::SubscriptionInbox;
use trogonai_harness_acp::session_host::{SessionHost, SessionHostError};
use trogonai_harness_acp::worker_handoff::{WorkerError, WorkerInbox, WorkerSession};
use trogonai_harness_acp::worker_scheduler::{RescanReport, SchedulerBounds, WorkerActivationSource, WorkerBinding};
use trogonai_harness_agent::external_subscription::{
    MAX_SUBSCRIPTION_EVENTS, ProducerGeneration, ProducerPosition, SubscriptionDrainLimit, SubscriptionError,
    SubscriptionEvent, SubscriptionEventKind, SubscriptionGeneration, SubscriptionId, SubscriptionReceipt,
    SubscriptionRegistration,
};
use trogonai_harness_agent::external_work::{DeliveryId, ExternalOperationId, ProducerId, RegisteredOperation};
use trogonai_harness_agent::portable_journal::{Journal, JournalInputId, JournalToolResult};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::handoff::{
    ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, Settlement, WorkerClaim, WorkerId,
};
use trogonai_harness_host::journal::{JournalEpoch, JournalId};
use trogonai_harness_host::memory::{FixedClock, MemoryJournalStore, OfflineTransport};
use trogonai_harness_types::{
    ContentHash, FinishReason, Message, ModelId, PersistedToolStatus, ProviderCompletion, ToolCall, ToolCallId,
    ToolName, UnixMillis,
};

type Host = SessionHost<OfflineTransport>;

fn producer() -> ProducerId {
    ProducerId::new("configured-watch-service").unwrap()
}

fn producer_generation(value: u64) -> ProducerGeneration {
    ProducerGeneration::new(value).unwrap()
}

fn generation(value: u64) -> SubscriptionGeneration {
    SubscriptionGeneration::new(value).unwrap()
}

fn subscription() -> SubscriptionId {
    SubscriptionId::new("configured-watch").unwrap()
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("watch_status").unwrap(),
        r#"{"target":"configured-target"}"#.to_owned(),
    )
}

fn operation() -> RegisteredOperation {
    RegisteredOperation {
        id: ExternalOperationId::new("watch-establishment").unwrap(),
        call: call("watch-establishment-call"),
        request_digest: ContentHash::of(b"admitted watch request"),
    }
}

fn event(position: u64, kind: SubscriptionEventKind, text: &str) -> SubscriptionEvent {
    SubscriptionEvent {
        subscription: subscription(),
        generation: generation(1),
        position: ProducerPosition::new(position).unwrap(),
        delivery: DeliveryId::new(format!("watch-delivery-{position}")).unwrap(),
        kind,
        text: text.to_owned(),
    }
}

fn request(binding: &WorkerBinding, worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: binding.journal.clone(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(60_000),
        recovery_limit: RecoveryLimit::default(),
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

fn wait<T>(future: impl Future<Output = T>) -> T {
    let mut future = Box::pin(future);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match future
            .as_mut()
            .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
        {
            Poll::Ready(value) => return value,
            Poll::Pending => {
                assert!(Instant::now() < deadline, "bounded public journey progress");
                std::thread::yield_now();
            }
        }
    }
}

struct Model {
    reply: Option<ToolCall>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl Model {
    fn new(reply: Option<ToolCall>) -> Arc<Self> {
        Arc::new(Self {
            reply,
            requests: Mutex::default(),
        })
    }
}

#[async_trait]
impl StreamProvider for Model {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let mut events = Vec::new();
        let tool_calls = if let Some(call) = &self.reply {
            events.push(Ok(StreamEvent::ToolCallStarted {
                id: call.id.clone(),
                name: call.name.clone(),
            }));
            events.push(Ok(StreamEvent::ToolArguments {
                id: call.id.clone(),
                chunk: call.arguments_json.clone(),
            }));
            vec![call.clone()]
        } else {
            events.push(Ok(StreamEvent::Content("observed".into())));
            Vec::new()
        };
        events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            content: self.reply.is_none().then(|| "observed".to_owned()),
            tool_calls,
            finish_reason: Some(if self.reply.is_some() {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }),
            ..ProviderCompletion::default()
        }))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("offline/model").unwrap()])
    }
}

struct Live(Arc<AtomicUsize>);

impl Drop for Live {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Watch {
    spec: ToolSpec,
    calls: AtomicUsize,
    live: Arc<AtomicUsize>,
}

impl Watch {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("watch_status").unwrap(),
                description: "Establish an admitted read-only watch".to_owned(),
                input_schema: json!({
                    "type": "object",
                    "properties": {"target": {"type": "string"}},
                    "required": ["target"]
                }),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            },
            calls: AtomicUsize::new(0),
            live: Arc::default(),
        })
    }
}

#[async_trait(?Send)]
impl Tool for Watch {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, args: serde_json::Value, _: &ToolContext) -> Result<ToolOutcome, ToolError> {
        assert_eq!(args, json!({"target": "configured-target"}));
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.live.fetch_add(1, Ordering::SeqCst);
        let _live = Live(self.live.clone());
        std::future::pending().await
    }
}

struct Fixture {
    store: Arc<dyn HandoffStore>,
    binding: WorkerBinding,
    precursor: WorkerClaim,
    initial: Arc<Model>,
    resumed: Arc<Model>,
    watch: Arc<Watch>,
    identity: usize,
}

impl Fixture {
    async fn seed(store: Arc<dyn HandoffStore>, identity: usize) -> Self {
        Self::seed_with_second(store, identity, None).await
    }

    async fn seed_with_second(store: Arc<dyn HandoffStore>, identity: usize, second: Option<SubscriptionId>) -> Self {
        let initial = Model::new(Some(operation().call));
        let watch = Watch::new();
        let runtime = runtime::observing_runtime(
            initial.clone(),
            Arc::new(FixedClock::new()),
            identity,
            trogonai_harness_tooling::Registry::new().with(watch.clone()).unwrap(),
        )
        .await
        .unwrap();
        let binding = WorkerBinding {
            session: runtime.id().clone(),
            journal: JournalId::new(format!("subscription-host-{identity}")).unwrap(),
        };
        WorkerInbox::new(store.clone(), binding.journal.clone())
            .enqueue(
                JournalInputId::new("actual-watch-request").unwrap(),
                "watch the admitted status",
                &[],
            )
            .await
            .unwrap();
        let worker = WorkerSession::claim(runtime, store.clone(), request(&binding, "establish-watch", None))
            .await
            .unwrap();
        let original = worker.claim_receipt().clone();
        let mut task = worker.run().await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while watch.calls.load(Ordering::SeqCst) == 0 {
            assert!(
                task.as_mut()
                    .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                    .is_pending()
            );
            assert!(Instant::now() < deadline, "actual registered tool must start");
        }
        assert_eq!(initial.requests.lock().unwrap().len(), 1);
        assert_eq!(watch.live.load(Ordering::SeqCst), 1);
        let journal = Journal::open(store.clone(), binding.journal.clone()).await.unwrap();
        assert_eq!(
            journal
                .state()
                .open_turn()
                .unwrap()
                .ambiguous_calls()
                .cloned()
                .collect::<Vec<_>>(),
            vec![operation().call]
        );
        drop(journal);
        let external = ExternalInbox::new(store.clone(), binding.journal.clone(), producer());
        external.register(&original, operation()).await.unwrap();
        let subscriptions = SubscriptionInbox::new(
            store.clone(),
            binding.journal.clone(),
            producer(),
            producer_generation(1),
        );
        subscriptions
            .establish(
                &original,
                SubscriptionRegistration {
                    id: subscription(),
                    operation: operation().id,
                    generation: generation(1),
                    expires_at: UnixMillis::new(1_000),
                },
                UnixMillis::new(0),
            )
            .await
            .unwrap();
        if let Some(second) = &second {
            subscriptions
                .establish(
                    &original,
                    SubscriptionRegistration {
                        id: second.clone(),
                        operation: operation().id,
                        generation: generation(1),
                        expires_at: UnixMillis::new(1_000),
                    },
                    UnixMillis::new(0),
                )
                .await
                .unwrap();
        }
        drop(task);
        worker.engine_stop().await.unwrap();
        drop(worker);
        assert_eq!(watch.live.load(Ordering::SeqCst), 0);
        let receipt = external
            .accept(
                &operation().id,
                DeliveryId::new("watch-established").unwrap(),
                JournalToolResult::new(
                    operation().call.id,
                    operation().call.name,
                    PersistedToolStatus::Success,
                    "watch established".to_owned(),
                    Vec::new(),
                ),
            )
            .await
            .unwrap();
        let precursor = store
            .claim(request(&binding, "activate-watch", Some(original.epoch())))
            .await
            .unwrap();
        external.apply_result(&precursor, &receipt).await.unwrap();
        subscriptions
            .activate(&precursor, &subscription(), UnixMillis::new(0))
            .await
            .unwrap();
        if let Some(second) = &second {
            subscriptions
                .activate(&precursor, second, UnixMillis::new(0))
                .await
                .unwrap();
        }
        let state = WorkerInbox::new(store.clone(), binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        assert!(state.open_turn().unwrap().ambiguous_calls().next().is_none());
        assert_eq!(state.inputs().len(), 1);
        assert_eq!(state.pending_inputs().count(), 0);
        assert_eq!(watch.calls.load(Ordering::SeqCst), 1);
        Self {
            store,
            binding,
            precursor,
            initial,
            resumed: Model::new(None),
            watch,
            identity,
        }
    }

    fn inbox(&self) -> SubscriptionInbox {
        SubscriptionInbox::new(
            self.store.clone(),
            self.binding.journal.clone(),
            producer(),
            producer_generation(1),
        )
    }

    fn source(&self) -> Rc<Source> {
        Source::new(
            self.store.clone(),
            self.binding.clone(),
            self.precursor.clone(),
            self.resumed.clone(),
            self.watch.clone(),
            self.identity,
        )
    }
}

struct Source {
    store: Arc<dyn HandoffStore>,
    binding: WorkerBinding,
    stale: WorkerClaim,
    predecessor: Cell<JournalEpoch>,
    model: Arc<Model>,
    watch: Arc<Watch>,
    identity: usize,
    activations: Cell<usize>,
    applied: RefCell<Vec<SubscriptionReceipt>>,
    drain_passes: Cell<usize>,
}

impl Source {
    fn new(
        store: Arc<dyn HandoffStore>,
        binding: WorkerBinding,
        stale: WorkerClaim,
        model: Arc<Model>,
        watch: Arc<Watch>,
        identity: usize,
    ) -> Rc<Self> {
        Rc::new(Self {
            store,
            binding,
            predecessor: Cell::new(stale.epoch()),
            stale,
            model,
            watch,
            identity,
            activations: Cell::new(0),
            applied: RefCell::default(),
            drain_passes: Cell::new(MAX_SUBSCRIPTION_EVENTS),
        })
    }
}

#[async_trait(?Send)]
impl WorkerActivationSource<OfflineTransport> for Source {
    async fn activate(&self, binding: &WorkerBinding) -> Result<WorkerSession<OfflineTransport>, WorkerError> {
        assert_eq!(binding, &self.binding);
        let activation = self.activations.get() + 1;
        self.activations.set(activation);
        let request = request(
            binding,
            &format!("continue-watch-{activation}"),
            Some(self.predecessor.get()),
        );
        let claim = self.store.claim(request.clone()).await?;
        let inbox = SubscriptionInbox::new(
            self.store.clone(),
            binding.journal.clone(),
            producer(),
            producer_generation(1),
        );
        assert_eq!(self.store.check(&self.stale), Err(HandoffError::Fenced));
        assert!(
            inbox
                .apply_ready(
                    &self.stale,
                    SubscriptionDrainLimit::new(32).unwrap(),
                    UnixMillis::new(10)
                )
                .await
                .is_err(),
            "a predecessor cannot apply subscription data"
        );
        for _ in 0..self.drain_passes.get() {
            let drain = inbox
                .apply_ready(&claim, SubscriptionDrainLimit::new(32).unwrap(), UnixMillis::new(10))
                .await
                .map_err(|error| WorkerError::Admission(error.to_string()))?;
            if drain.applied.is_empty() {
                break;
            }
            self.applied.borrow_mut().extend(drain.applied);
        }
        let runtime = runtime::observing_runtime(
            self.model.clone(),
            Arc::new(FixedClock::new()),
            self.identity,
            trogonai_harness_tooling::Registry::new()
                .with(self.watch.clone())
                .unwrap(),
        )
        .await
        .map_err(WorkerError::Admission)?;
        assert_eq!(runtime.id(), &binding.session);
        let worker = WorkerSession::claim(runtime, self.store.clone(), request).await?;
        assert_eq!(worker.claim_receipt(), &claim);
        self.predecessor.set(claim.epoch());
        Ok(worker)
    }
}

async fn recover_once(fixture: Fixture, reopen: impl FnOnce() -> Arc<dyn HandoffStore>) {
    let source = fixture.source();
    let service = Host::new(bounds());
    let client = service
        .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
        .unwrap();
    assert_eq!(source.activations.get(), 0);
    assert_eq!(fixture.initial.requests.lock().unwrap().len(), 1);
    let ingress = service
        .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
        .expect("trusted subscription ingress must attach after real establishment");
    drop(client);
    let trigger = event(1, SubscriptionEventKind::Trigger, "retained-watch-observation");
    assert_eq!(source.activations.get(), 0);
    assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 0);
    drop(service);
    assert!(ingress.rescan(UnixMillis::new(2)).await.is_err());
    assert!(ingress.accept(trigger.clone(), UnixMillis::new(1)).await.is_err());
    drop(ingress);
    drop(source);
    let accepted = fixture
        .inbox()
        .accept(trigger.clone(), UnixMillis::new(1))
        .await
        .unwrap();
    assert_eq!(accepted.event, trigger);
    assert_eq!(fixture.inbox().pending().await.unwrap(), vec![accepted.clone()]);

    let Fixture {
        store,
        binding,
        precursor,
        initial,
        resumed,
        watch,
        identity,
    } = fixture;
    drop(store);
    let fresh = reopen();
    let source = Source::new(
        fresh.clone(),
        binding.clone(),
        precursor,
        resumed.clone(),
        watch.clone(),
        identity,
    );
    let mut service = Host::new(bounds());
    let client = service
        .register(binding.clone(), fresh.clone(), source.clone())
        .unwrap();
    let ingress = service
        .subscription_ingress(&binding.session, producer(), producer_generation(1))
        .unwrap();
    let history = client.reconnect().await.unwrap();
    assert_eq!(history.inputs().len(), 1);
    assert_eq!(history.pending_inputs().count(), 0);
    client.events_after(None, ReplayLimit::default()).await.unwrap();
    assert_eq!(source.activations.get(), 0);
    assert_eq!(resumed.requests.lock().unwrap().len(), 0);
    assert_eq!(ingress.rescan(UnixMillis::new(2)).await.unwrap().queued_scopes, 1);
    assert_eq!(
        service.stats().hint_bytes,
        0,
        "subscription receipts are not fabricated input hints"
    );
    let duplicate = ingress.accept(trigger, UnixMillis::new(2)).await.unwrap();
    assert_eq!(duplicate.receipt, accepted);
    assert_eq!(
        ingress.rescan(UnixMillis::new(2)).await.unwrap(),
        RescanReport::default()
    );
    drop(client);
    let completion = wait(service.drive_next()).unwrap().unwrap();
    assert_eq!(completion.binding, binding);
    assert_eq!(completion.settlement, Settlement::Completed);
    assert_eq!(source.activations.get(), 1);
    assert_eq!(*source.applied.borrow(), vec![accepted.clone()]);
    assert_eq!(watch.calls.load(Ordering::SeqCst), 1);
    assert_eq!(watch.live.load(Ordering::SeqCst), 0);
    assert_eq!(initial.requests.lock().unwrap().len(), 1);
    {
        let requests = resumed.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let observations = requests[0]
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::ExternalObservation { observation } => Some(observation),
                Message::User { content, .. } => {
                    assert!(!content.contains("retained-watch-observation"));
                    None
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].text, "retained-watch-observation");
        drop(requests);
    }
    let inbox = SubscriptionInbox::new(
        fresh.clone(),
        binding.journal.clone(),
        producer(),
        producer_generation(1),
    );
    assert!(inbox.pending().await.unwrap().is_empty());
    assert_eq!(
        ingress
            .accept(accepted.event, UnixMillis::new(3))
            .await
            .unwrap()
            .receipt,
        duplicate.receipt
    );
    assert_eq!(
        ingress.rescan(UnixMillis::new(3)).await.unwrap(),
        RescanReport::default()
    );
    assert!(wait(service.drive_next()).unwrap().is_none());
    assert_eq!(source.activations.get(), 1);
    assert_eq!(resumed.requests.lock().unwrap().len(), 1);
    let state = WorkerInbox::new(fresh, binding.journal).reconnect().await.unwrap();
    assert_eq!(state.inputs().len(), 1);
    assert_eq!(state.history().len(), 1);
    assert!(state.open_turn().is_none());
    service.shutdown().await.unwrap();
    assert!(
        ingress
            .accept(
                event(2, SubscriptionEventKind::Trigger, "after shutdown"),
                UnixMillis::new(3)
            )
            .await
            .is_err()
    );
}

#[test]
fn worker_free_subscription_delivery_recovers_once_under_a_fresh_claim_without_user_input() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let fixture = Fixture::seed(store.clone(), 31).await;
        recover_once(fixture, || store).await;
    });
}

#[test]
fn progress_and_producer_gaps_remain_deferred_until_a_retained_trigger_becomes_ordered() {
    block_on(async {
        let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 32).await;
        let source = fixture.source();
        let mut service = Host::new(bounds());
        let client = service
            .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
            .unwrap();
        drop(client);
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let first = ingress
            .accept(
                event(1, SubscriptionEventKind::Progress, "progress-only"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(first.scheduling.unwrap(), RescanReport::default());
        let third = ingress
            .accept(
                event(3, SubscriptionEventKind::Trigger, "ordered-observation"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(third.scheduling.unwrap(), RescanReport::default());
        assert_eq!(service.stats().ready_scopes, 0);
        assert!(wait(service.drive_next()).unwrap().is_none());
        assert_eq!(source.activations.get(), 0);
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 0);
        let second = ingress
            .accept(
                event(2, SubscriptionEventKind::Progress, "fills-the-gap"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(second.scheduling.unwrap().queued_scopes, 1);
        assert_eq!(service.stats().hint_bytes, 0);
        let done = wait(service.drive_next()).unwrap().unwrap();
        assert_eq!(done.settlement, Settlement::Completed);
        assert_eq!(
            *source.applied.borrow(),
            vec![first.receipt, second.receipt, third.receipt.clone()]
        );
        {
            let requests = fixture.resumed.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            let observations = requests[0]
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::ExternalObservation { observation } => Some(observation.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(observations, vec!["ordered-observation"]);
            drop(requests);
        }
        let mut conflict = third.receipt.event.clone();
        conflict.text = "cannot replace accepted bytes".to_owned();
        assert!(matches!(
            ingress.accept(conflict, UnixMillis::new(2)).await,
            Err(SessionHostError::Subscription(SubscriptionError::Conflict))
        ));
        let mut stale = event(4, SubscriptionEventKind::Trigger, "wrong generation");
        stale.generation = generation(2);
        assert!(matches!(
            ingress.accept(stale, UnixMillis::new(2)).await,
            Err(SessionHostError::Subscription(SubscriptionError::StaleGeneration))
        ));
        let mut unknown = event(4, SubscriptionEventKind::Trigger, "unknown relationship");
        unknown.subscription = SubscriptionId::new("callback-selected-relationship").unwrap();
        assert!(matches!(
            ingress.accept(unknown, UnixMillis::new(2)).await,
            Err(SessionHostError::Subscription(SubscriptionError::Unknown))
        ));
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        assert_eq!(service.stats().active_workers, 0);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn subscription_acknowledgements_survive_ready_capacity_and_cannot_route_between_sessions() {
    block_on(async {
        let store = Arc::new(MemoryJournalStore::default());
        let first = Fixture::seed(store.clone(), 33).await;
        let second = Fixture::seed(store, 34).await;
        let first_source = first.source();
        let second_source = second.source();
        let mut capacity = bounds();
        capacity.ready_scopes = NonZeroUsize::MIN;
        capacity.active_workers = NonZeroUsize::MIN;
        let mut service = Host::new(capacity);
        drop(
            service
                .register(first.binding.clone(), first.store.clone(), first_source.clone())
                .unwrap(),
        );
        drop(
            service
                .register(second.binding.clone(), second.store.clone(), second_source.clone())
                .unwrap(),
        );
        let first_ingress = service
            .subscription_ingress(&first.binding.session, producer(), producer_generation(1))
            .unwrap();
        let second_ingress = service
            .subscription_ingress(&second.binding.session, producer(), producer_generation(1))
            .unwrap();
        let wrong_producer = service
            .subscription_ingress(
                &second.binding.session,
                ProducerId::new("unadmitted-producer").unwrap(),
                producer_generation(1),
            )
            .unwrap();
        assert!(matches!(
            wrong_producer
                .accept(
                    event(1, SubscriptionEventKind::Trigger, "cannot select the other producer"),
                    UnixMillis::new(1)
                )
                .await,
            Err(SessionHostError::Subscription(SubscriptionError::Unknown))
        ));
        let first_receipt = first_ingress
            .accept(
                event(1, SubscriptionEventKind::Trigger, "first-session-data"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(first_receipt.scheduling.unwrap().queued_scopes, 1);
        let second_receipt = second_ingress
            .accept(
                event(1, SubscriptionEventKind::Trigger, "second-session-data"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(second_receipt.scheduling.unwrap().deferred_scopes, 1);
        assert_eq!(
            second.inbox().pending().await.unwrap(),
            vec![second_receipt.receipt.clone()]
        );
        assert_eq!(service.stats().ready_scopes, 1);
        assert_eq!(service.stats().active_workers, 0);
        assert_eq!(service.stats().hint_bytes, 0);
        assert_eq!(second_source.activations.get(), 0);
        assert_eq!(wait(service.drive_next()).unwrap().unwrap().binding, first.binding);
        assert!(service.stats().active_workers <= 1);
        assert!(service.stats().ready_scopes <= 1);
        assert_eq!(wait(service.drive_next()).unwrap().unwrap().binding, second.binding);
        assert_eq!(*first_source.applied.borrow(), vec![first_receipt.receipt]);
        assert_eq!(*second_source.applied.borrow(), vec![second_receipt.receipt]);
        for (fixture, expected, excluded) in [
            (&first, "first-session-data", "second-session-data"),
            (&second, "second-session-data", "first-session-data"),
        ] {
            {
                let requests = fixture.resumed.requests.lock().unwrap();
                assert_eq!(requests.len(), 1);
                let text = format!("{:?}", requests[0].messages);
                assert!(text.contains(expected));
                assert!(!text.contains(excluded));
            }
            let state = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
                .reconnect()
                .await
                .unwrap();
            assert_eq!(state.inputs().len(), 1);
            assert_eq!(state.history().len(), 1);
        }
        assert_eq!(service.stats().active_workers, 0);
        assert_eq!(service.stats().hint_bytes, 0);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn an_idle_subscription_retains_data_without_manufacturing_a_user_turn() {
    block_on(async {
        let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 35).await;
        let source = fixture.source();
        let worker = source.activate(&fixture.binding).await.unwrap();
        assert_eq!(wait(worker.run().await.unwrap()).unwrap(), Settlement::Completed);
        drop(worker);
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 1);
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let accepted = ingress
            .accept(
                event(1, SubscriptionEventKind::Trigger, "idle deferred data"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(accepted.scheduling.unwrap(), RescanReport::default());
        assert_eq!(
            ingress.rescan(UnixMillis::new(1)).await.unwrap(),
            RescanReport::default()
        );
        assert!(wait(service.drive_next()).unwrap().is_none());
        assert_eq!(source.activations.get(), 1);
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 1);
        assert_eq!(fixture.inbox().pending().await.unwrap(), vec![accepted.receipt]);
        let state = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        assert_eq!(state.inputs().len(), 1);
        assert_eq!(state.history().len(), 1);
        assert!(state.open_turn().is_none());
        service.shutdown().await.unwrap();
    });
}

#[test]
fn stale_producer_capabilities_and_expired_relationships_cannot_reconstruct_readiness() {
    block_on(async {
        let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 36).await;
        let source = fixture.source();
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let old = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let rotated = SubscriptionInbox::new(
            fixture.store.clone(),
            fixture.binding.journal.clone(),
            producer(),
            producer_generation(2),
        );
        rotated
            .renew(
                &fixture.precursor,
                &subscription(),
                generation(1),
                generation(2),
                UnixMillis::new(2_000),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        let mut current = event(1, SubscriptionEventKind::Trigger, "new producer generation");
        current.generation = generation(2);
        rotated.accept(current, UnixMillis::new(2)).await.unwrap();
        let report = old.rescan(UnixMillis::new(2)).await;
        assert!(
            match report {
                Err(_) => true,
                Ok(report) => report == RescanReport::default(),
            },
            "an old producer binding must not discover new-generation work"
        );
        assert_eq!(service.stats().ready_scopes, 0);
        assert!(wait(service.drive_next()).unwrap().is_none());
        assert_eq!(source.activations.get(), 0);
        let current = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(2))
            .unwrap();
        assert_eq!(
            current.rescan(UnixMillis::new(2_000)).await.unwrap(),
            RescanReport::default()
        );
        assert_eq!(service.stats().ready_scopes, 0);
        rotated.expire(&subscription(), UnixMillis::new(2_000)).await.unwrap();
        assert_eq!(
            current.rescan(UnixMillis::new(2_000)).await.unwrap(),
            RescanReport::default()
        );
        assert_eq!(source.activations.get(), 0);
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 0);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn an_ordered_trigger_beyond_one_progress_drain_page_still_requests_one_continuation() {
    block_on(async {
        let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 38).await;
        let source = fixture.source();
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        for position in 1..=33 {
            let accepted = ingress
                .accept(
                    event(
                        position,
                        SubscriptionEventKind::Progress,
                        &format!("progress-only-{position}"),
                    ),
                    UnixMillis::new(1),
                )
                .await
                .unwrap();
            assert_eq!(accepted.scheduling.unwrap(), RescanReport::default());
        }
        assert_eq!(service.stats().ready_scopes, 0);
        assert!(wait(service.drive_next()).unwrap().is_none());
        assert_eq!(source.activations.get(), 0);
        let accepted = ingress
            .accept(
                event(34, SubscriptionEventKind::Trigger, "beyond-the-progress-page"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(accepted.scheduling.unwrap().queued_scopes, 1);
        assert_eq!(
            wait(service.drive_next()).unwrap().unwrap().settlement,
            Settlement::Completed
        );
        assert_eq!(source.activations.get(), 1);
        {
            let applied = source.applied.borrow();
            assert_eq!(applied.len(), 34);
            assert_eq!(applied.last(), Some(&accepted.receipt));
            drop(applied);
        }
        {
            let requests = fixture.resumed.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            let observations = requests[0]
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::ExternalObservation { observation } => Some(observation.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(observations, vec!["beyond-the-progress-page"]);
            drop(requests);
        }
        assert!(fixture.inbox().pending().await.unwrap().is_empty());
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        assert_eq!(service.stats().hint_bytes, 0);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn subscription_intake_cannot_interrupt_an_unanswered_real_tool() {
    block_on(async {
        let mut fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 39).await;
        let model = Model::new(Some(call("unrelated-live-tool")));
        let runtime = runtime::observing_runtime(
            model.clone(),
            Arc::new(FixedClock::new()),
            fixture.identity,
            trogonai_harness_tooling::Registry::new()
                .with(fixture.watch.clone())
                .unwrap(),
        )
        .await
        .unwrap();
        let worker = WorkerSession::claim(
            runtime,
            fixture.store.clone(),
            request(
                &fixture.binding,
                "unrelated-live-worker",
                Some(fixture.precursor.epoch()),
            ),
        )
        .await
        .unwrap();
        fixture.precursor = worker.claim_receipt().clone();
        let mut task = worker.run().await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while fixture.watch.calls.load(Ordering::SeqCst) < 2 {
            assert!(
                task.as_mut()
                    .poll(&mut Context::from_waker(futures_util::task::noop_waker_ref()))
                    .is_pending()
            );
            assert!(Instant::now() < deadline, "real unrelated tool must start");
        }
        let source = fixture.source();
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let accepted = ingress
            .accept(
                event(1, SubscriptionEventKind::Trigger, "defer behind the actual tool"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(accepted.scheduling.unwrap(), RescanReport::default());
        assert_eq!(
            ingress.rescan(UnixMillis::new(1)).await.unwrap(),
            RescanReport::default()
        );
        assert!(wait(service.drive_next()).unwrap().is_none());
        assert_eq!(source.activations.get(), 0);
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 2);
        assert_eq!(fixture.watch.live.load(Ordering::SeqCst), 1);
        assert_eq!(model.requests.lock().unwrap().len(), 1);
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 0);
        assert_eq!(fixture.inbox().pending().await.unwrap(), vec![accepted.receipt]);
        let state = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        assert_eq!(
            state
                .open_turn()
                .unwrap()
                .ambiguous_calls()
                .cloned()
                .collect::<Vec<_>>(),
            vec![call("unrelated-live-tool")]
        );
        service.shutdown().await.unwrap();
        assert_eq!(fixture.watch.live.load(Ordering::SeqCst), 1);
        drop(task);
        worker.engine_stop().await.unwrap();
        drop(worker);
        assert_eq!(fixture.watch.live.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn revoked_and_final_subscription_lifecycles_cannot_reconstruct_readiness() {
    block_on(async {
        for (identity, terminal) in [(40, false), (41, true)] {
            let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), identity).await;
            let inbox = fixture.inbox();
            let kind = if terminal {
                SubscriptionEventKind::Final
            } else {
                SubscriptionEventKind::Trigger
            };
            inbox
                .accept(event(1, kind, "closed lifecycle data"), UnixMillis::new(1))
                .await
                .unwrap();
            if terminal {
                let drain = inbox
                    .apply_ready(
                        &fixture.precursor,
                        SubscriptionDrainLimit::new(1).unwrap(),
                        UnixMillis::new(1),
                    )
                    .await
                    .unwrap();
                assert_eq!(drain.applied.len(), 1);
                assert_eq!(
                    inbox.inspect(&subscription()).await.unwrap().status,
                    trogonai_harness_agent::external_subscription::SubscriptionStatus::Final,
                );
            } else {
                inbox.cancel(&fixture.precursor, &subscription()).await.unwrap();
                assert_eq!(
                    inbox.inspect(&subscription()).await.unwrap().status,
                    trogonai_harness_agent::external_subscription::SubscriptionStatus::LocallyRevoked,
                );
            }
            let source = fixture.source();
            let mut service = Host::new(bounds());
            drop(
                service
                    .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                    .unwrap(),
            );
            let ingress = service
                .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
                .unwrap();
            assert_eq!(
                ingress.rescan(UnixMillis::new(2)).await.unwrap(),
                RescanReport::default()
            );
            assert!(wait(service.drive_next()).unwrap().is_none());
            assert_eq!(source.activations.get(), 0);
            assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 0);
            assert!(matches!(
                ingress
                    .accept(
                        event(2, SubscriptionEventKind::Trigger, "cannot revive"),
                        UnixMillis::new(2)
                    )
                    .await,
                Err(SessionHostError::Subscription(SubscriptionError::Closed))
            ));
            assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
            service.shutdown().await.unwrap();
        }
    });
}

#[cfg(unix)]
#[path = "support/session_host_subscription_native.rs"]
mod native_tests;

#[test]
fn a_revoked_queued_subscription_does_not_activate_without_other_durable_work() {
    block_on(async {
        let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 41).await;
        let source = fixture.source();
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let accepted = ingress
            .accept(
                event(1, SubscriptionEventKind::Trigger, "revoked before activation"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(accepted.scheduling.unwrap().queued_scopes, 1);
        assert_eq!(service.stats().ready_scopes, 1);
        fixture
            .inbox()
            .cancel(&fixture.precursor, &subscription())
            .await
            .unwrap();
        assert!(fixture.inbox().pending().await.unwrap().is_empty());
        assert_eq!(
            ingress.rescan(UnixMillis::new(2)).await.unwrap(),
            RescanReport::default()
        );
        assert!(
            wait(service.drive_next()).unwrap().is_none(),
            "withdrawn subscription readiness cannot continue an otherwise unrequested open turn"
        );
        assert_eq!(source.activations.get(), 0);
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 0);
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        let state = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        assert_eq!(state.inputs().len(), 1);
        assert!(state.open_turn().is_some());
        assert_eq!(state.history().len(), 0);
        assert_eq!(service.stats().active_workers, 0);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn revoked_subscription_readiness_preserves_an_explicit_host_rescan_reason() {
    block_on(async {
        let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 42).await;
        let source = fixture.source();
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        assert_eq!(
            ingress
                .accept(
                    event(1, SubscriptionEventKind::Trigger, "revoked observation"),
                    UnixMillis::new(1)
                )
                .await
                .unwrap()
                .scheduling
                .unwrap()
                .queued_scopes,
            1
        );
        service.rescan().await.unwrap();
        fixture
            .inbox()
            .cancel(&fixture.precursor, &subscription())
            .await
            .unwrap();
        assert_eq!(
            ingress.rescan(UnixMillis::new(2)).await.unwrap(),
            RescanReport::default()
        );
        assert_eq!(
            wait(service.drive_next()).unwrap().unwrap().settlement,
            Settlement::Completed
        );
        assert_eq!(source.activations.get(), 1);
        assert!(source.applied.borrow().is_empty());
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 1);
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn a_later_admitted_expiry_time_invalidates_an_already_queued_subscription() {
    block_on(async {
        let fixture = Fixture::seed(Arc::new(MemoryJournalStore::default()), 43).await;
        let source = fixture.source();
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        let accepted = ingress
            .accept(
                event(1, SubscriptionEventKind::Trigger, "expires while queued"),
                UnixMillis::new(1),
            )
            .await
            .unwrap();
        assert_eq!(accepted.scheduling.unwrap().queued_scopes, 1);
        assert_eq!(fixture.inbox().pending().await.unwrap(), vec![accepted.receipt]);
        let relationship = fixture.inbox().inspect(&subscription()).await.unwrap();
        assert_eq!(
            relationship.status,
            trogonai_harness_agent::external_subscription::SubscriptionStatus::Active
        );
        assert_eq!(relationship.registration.expires_at, UnixMillis::new(1_000));
        assert_eq!(
            ingress.rescan(UnixMillis::new(1_000)).await.unwrap(),
            RescanReport::default()
        );
        assert!(
            wait(service.drive_next()).unwrap().is_none(),
            "newer admitted expiry evidence must invalidate an older queued readiness time"
        );
        assert_eq!(source.activations.get(), 0);
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 0);
        assert_eq!(fixture.inbox().pending().await.unwrap().len(), 1);
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        service.shutdown().await.unwrap();
    });
}

#[test]
fn a_bounded_page_can_apply_another_originally_eligible_subscription_observation() {
    block_on(async {
        let second = SubscriptionId::new("second-ready-watch").unwrap();
        let fixture =
            Fixture::seed_with_second(Arc::new(MemoryJournalStore::default()), 44, Some(second.clone())).await;
        let source = fixture.source();
        source.drain_passes.set(1);
        let mut service = Host::new(bounds());
        drop(
            service
                .register(fixture.binding.clone(), fixture.store.clone(), source.clone())
                .unwrap(),
        );
        let ingress = service
            .subscription_ingress(&fixture.binding.session, producer(), producer_generation(1))
            .unwrap();
        for position in 1..=33 {
            assert_eq!(
                ingress
                    .accept(
                        event(position, SubscriptionEventKind::Progress, "passive progress"),
                        UnixMillis::new(1)
                    )
                    .await
                    .unwrap()
                    .scheduling
                    .unwrap(),
                RescanReport::default()
            );
        }
        let delayed = ingress
            .accept(
                event(34, SubscriptionEventKind::Trigger, "later-page observation"),
                UnixMillis::new(1),
            )
            .await
            .unwrap()
            .receipt;
        let mut immediate = event(1, SubscriptionEventKind::Trigger, "bounded-page observation");
        immediate.subscription = second;
        immediate.delivery = DeliveryId::new("second-ready-delivery").unwrap();
        let immediate = ingress.accept(immediate, UnixMillis::new(1)).await.unwrap().receipt;
        assert_eq!(service.stats().ready_scopes, 1);
        assert_eq!(fixture.inbox().pending().await.unwrap().len(), 35);
        assert_eq!(
            wait(service.drive_next()).unwrap().unwrap().settlement,
            Settlement::Completed,
            "one canonical bounded page applied a different originally eligible observation"
        );
        assert_eq!(source.activations.get(), 1);
        {
            let applied = source.applied.borrow();
            assert_eq!(applied.len(), 32);
            assert!(applied.contains(&immediate));
            assert!(!applied.contains(&delayed));
        }
        {
            let requests = fixture.resumed.requests.lock().unwrap();
            assert_eq!(requests.len(), 1);
            let observations = requests[0]
                .messages
                .iter()
                .filter_map(|message| match message {
                    Message::ExternalObservation { observation } => Some(observation.text.as_str()),
                    Message::User { content, .. } => {
                        assert!(!content.contains("bounded-page observation"));
                        None
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(observations, vec!["bounded-page observation"]);
        }
        let pending = fixture.inbox().pending().await.unwrap();
        assert_eq!(pending.len(), 3);
        assert!(pending.contains(&delayed));
        assert!(!pending.contains(&immediate));
        assert_eq!(fixture.watch.calls.load(Ordering::SeqCst), 1);
        let state = WorkerInbox::new(fixture.store.clone(), fixture.binding.journal.clone())
            .reconnect()
            .await
            .unwrap();
        assert_eq!(state.inputs().len(), 1);
        assert_eq!(state.history().len(), 1);
        assert!(state.open_turn().is_none());
        assert_eq!(
            ingress.rescan(UnixMillis::new(2)).await.unwrap(),
            RescanReport::default()
        );
        assert!(wait(service.drive_next()).unwrap().is_none());
        assert_eq!(fixture.resumed.requests.lock().unwrap().len(), 1);
        service.shutdown().await.unwrap();
    });
}

#[path = "session_host_subscriptions/unregister_ingress_tests.rs"]
mod unregister_ingress_tests;

#[path = "session_host_subscriptions/unregister_admitted_io_tests.rs"]
mod unregister_admitted_io_tests;
