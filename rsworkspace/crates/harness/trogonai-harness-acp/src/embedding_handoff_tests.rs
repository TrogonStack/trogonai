use super::*;
use crate::worker_handoff::{WorkerError, WorkerInbox, WorkerSession, WorkerTask};
use futures_executor::block_on;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::task::Poll;
use std::time::{Duration, SystemTime};
use trogonai_harness_agent::external_work::{DeliveryId, ExternalOperationId, ProducerId, RegisteredOperation};
use trogonai_harness_agent::portable_journal::JournalInputId;
use trogonai_harness_agent::portable_journal::JournalToolResult;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::handoff::{ClaimRequest, HandoffError, HandoffStore, RecoveryLimit, Settlement, WorkerId};
use trogonai_harness_host::journal::{JournalEpoch, JournalId};
use trogonai_harness_host::memory::{MemoryJournalStore, OfflineTransport};
use trogonai_harness_types::{ContentHash, PersistedToolStatus};
use trogonai_harness_types::{FinishReason, ProviderCompletion, ToolCall, ToolCallId, ToolName, UnixMillis};

#[path = "embedding_subscription_tests.rs"]
mod subscription_tests;

#[derive(Default)]
struct Scheduler {
    millis: AtomicI64,
    tick: Mutex<CancelToken>,
}

impl Scheduler {
    fn deadline(&self) {
        self.advance(1000);
    }
    fn advance(&self, millis: i64) {
        self.millis.store(millis, Ordering::SeqCst);
        let old = std::mem::replace(&mut *self.tick.lock().unwrap(), CancelToken::new());
        old.cancel();
    }
}

impl Clock for Scheduler {
    fn now(&self) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(self.millis.load(Ordering::SeqCst) as u64)
    }
    fn elapsed(&self) -> Duration {
        Duration::from_millis(self.millis.load(Ordering::SeqCst) as u64)
    }
}

#[async_trait::async_trait]
impl Timer for Scheduler {
    async fn sleep(&self, _: Duration) {
        let token = self.tick.lock().unwrap().clone();
        token.cancelled().await;
    }
}

enum Reply {
    Complete(Vec<ToolCall>),
    Hold,
    Failure,
    Takeover(ClaimRequest),
}

struct Model {
    store: Arc<MemoryJournalStore>,
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl Model {
    fn new(store: Arc<MemoryJournalStore>, replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(Self {
            store,
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::default(),
        })
    }
}

#[async_trait::async_trait]
impl StreamProvider for Model {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Reply::Complete(Vec::new()));
        let calls = match reply {
            Reply::Hold => return std::future::pending().await,
            Reply::Failure => {
                return Err(ProviderError::BadRequest("terminal fixture failure".to_owned()));
            }
            Reply::Takeover(request) => {
                let store = self.store.clone();
                let mut request = Some(request);
                return Ok(Box::pin(futures_util::stream::poll_fn(move |_| {
                    if let Some(request) = request.take() {
                        block_on(store.claim(request)).unwrap();
                    }
                    Poll::Ready(Some(Ok(StreamEvent::Content("stale".to_owned()))))
                })));
            }
            Reply::Complete(calls) => calls,
        };
        let mut events = vec![];
        if calls.is_empty() {
            events.push(Ok(StreamEvent::Content("done".to_owned())));
        }
        for call in &calls {
            events.push(Ok(StreamEvent::ToolCallStarted {
                id: call.id.clone(),
                name: call.name.clone(),
            }));
            events.push(Ok(StreamEvent::ToolArguments {
                id: call.id.clone(),
                chunk: call.arguments_json.clone(),
            }));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
            finish_reason: Some(if calls.is_empty() {
                FinishReason::Stop
            } else {
                FinishReason::ToolCalls
            }),
            content: calls.is_empty().then(|| "done".to_owned()),
            tool_calls: calls,
            ..ProviderCompletion::default()
        }))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct Effect {
    spec: ToolSpec,
    calls: AtomicUsize,
    hold: bool,
    validation_count: AtomicUsize,
    takeover: Mutex<Option<(usize, Arc<MemoryJournalStore>, ClaimRequest)>>,
}

impl Effect {
    fn new(hold: bool) -> Arc<Self> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("effect").unwrap(),
                description: "Fixture effect".to_owned(),
                input_schema: serde_json::json!({"type":"object"}),
                risk: ToolRisk::Irreversible,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            },
            calls: AtomicUsize::new(0),
            hold,
            validation_count: AtomicUsize::new(0),
            takeover: Mutex::default(),
        })
    }
}

#[async_trait::async_trait(?Send)]
impl Tool for Effect {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
    fn validate(&self, _: &serde_json::Value) -> Result<(), String> {
        let count = self.validation_count.fetch_add(1, Ordering::SeqCst) + 1;
        let mut takeover = self.takeover.lock().unwrap();
        if takeover.as_ref().is_some_and(|(target, _, _)| *target == count) {
            let (_, store, request) = takeover.take().unwrap();
            block_on(store.claim(request)).unwrap();
        }
        Ok(())
    }
    async fn call(&self, _: serde_json::Value, _: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.hold {
            std::future::pending().await
        } else {
            Ok(ToolOutcome::text("kept"))
        }
    }
}

fn effect_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("effect-1").unwrap(),
        ToolName::new("effect").unwrap(),
        "{}".to_owned(),
    )
}
fn id() -> JournalId {
    JournalId::new("workers").unwrap()
}
fn input(value: &str) -> JournalInputId {
    JournalInputId::new(value).unwrap()
}
fn request(worker: &str, predecessor: Option<JournalEpoch>) -> ClaimRequest {
    ClaimRequest {
        journal_id: id(),
        worker: WorkerId::new(worker).unwrap(),
        predecessor,
        deadline: UnixMillis::new(1000),
        recovery_limit: RecoveryLimit::new(2).unwrap(),
    }
}
fn runtime(model: Arc<Model>, effect: Arc<Effect>, scheduler: Arc<Scheduler>) -> SessionRuntime<OfflineTransport> {
    let runtime = tests::runtime_with_handler(Rc::new(crate::prompt::handle_prompt::AcpPromptHandler));
    {
        let mut state = block_on(runtime.state.lock());
        state.connection.borrow_mut().workspace_root = Some(runtime.active.settings().workspace_root.clone());
        let cfg = Rc::get_mut(&mut state.cfg).unwrap();
        cfg.stream_provider = Some(model);
        cfg.allow_native_tools = true;
        cfg.tool_registry = trogonai_harness_tooling::Registry::new().with(effect).unwrap();
        let host = Rc::get_mut(&mut state.host).unwrap();
        host.clock = scheduler.clone();
        host.timer = scheduler;
    }
    runtime.active.settings_mut().credential_source = Some(trogonai_harness_types::CredentialSource::AiGatewayApiKey);
    runtime.active.settings_mut().permission_mode = trogonai_harness_contracts::PermissionMode::Auto;
    runtime.active.settings_mut().permission_rules = trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
        trogonai_harness_permissions::rule::PermissionRule::new(
            "effect",
            "*",
            trogonai_harness_contracts::PermissionAction::Allow,
        ),
    ]);
    runtime
}
fn poll(task: &mut WorkerTask) -> Poll<Result<Settlement, WorkerError>> {
    task.as_mut()
        .poll(&mut std::task::Context::from_waker(futures_util::task::noop_waker_ref()))
}

#[test]
fn an_external_completion_resumes_the_real_worker_without_redispatching_its_interrupted_tool() {
    let (scheduler, store, prompts) = fixture();
    block_on(prompts.enqueue(input("external-prompt"), "run the admitted operation", &[])).unwrap();
    let effect = Effect::new(true);
    let first_model = Model::new(store.clone(), [Reply::Complete(vec![effect_call()])]);
    let worker = block_on(WorkerSession::claim(
        runtime(first_model.clone(), effect.clone(), scheduler.clone()),
        store.clone(),
        request("external-original", None),
    ))
    .unwrap();
    let claim = worker.claim_receipt().clone();
    let mut task = block_on(worker.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    assert_eq!(first_model.requests.lock().unwrap().len(), 1);

    let inbox = crate::external_inbox::ExternalInbox::new(
        store.clone(),
        id(),
        ProducerId::new("admitted-remote-effect").unwrap(),
    );
    let operation = RegisteredOperation {
        id: ExternalOperationId::new("admitted-remote-operation").unwrap(),
        call: effect_call(),
        request_digest: ContentHash::of(b"original admitted effect request"),
    };
    block_on(inbox.register(&claim, operation.clone())).unwrap();
    drop(task);
    drop(worker);

    let result = JournalToolResult::new(
        operation.call.id.clone(),
        operation.call.name.clone(),
        PersistedToolStatus::Success,
        "remote finished exactly once".to_owned(),
        Vec::new(),
    );
    let accepted = block_on(inbox.accept(
        &operation.id,
        DeliveryId::new("remote-terminal-result").unwrap(),
        result,
    ))
    .unwrap();
    let successor_request = request("external-successor", Some(claim.epoch()));
    let successor_claim = block_on(store.claim(successor_request.clone())).unwrap();
    block_on(inbox.apply_result(&successor_claim, &accepted)).unwrap();
    let next_model = Model::new(store.clone(), [Reply::Complete(Vec::new())]);
    let successor = block_on(WorkerSession::claim(
        runtime(next_model.clone(), effect.clone(), scheduler),
        store,
        successor_request,
    ))
    .unwrap();
    let mut task = block_on(successor.run()).unwrap();
    assert!(matches!(poll(&mut task), Poll::Ready(Ok(Settlement::Completed))));
    assert_eq!(
        effect.calls.load(Ordering::SeqCst),
        1,
        "the real dispatcher must not rerun the interrupted call"
    );
    let requests = next_model.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let transcript = format!("{:?}", requests[0].messages);
    assert!(transcript.contains("remote finished exactly once"));
    assert!(!transcript.contains("may have executed"));
}
fn fixture() -> (Arc<Scheduler>, Arc<MemoryJournalStore>, WorkerInbox) {
    let scheduler = Arc::new(Scheduler::default());
    let store = Arc::new(MemoryJournalStore::with_clock(scheduler.clone()));
    (scheduler, store.clone(), WorkerInbox::new(store, id()))
}

#[test]
fn input_ack_loss_reopens_exactly_once_and_queued_prompts_survive_outage() {
    let (_, store, inbox) = fixture();
    store.fail_next_append_after_write();
    assert!(block_on(inbox.enqueue(input("first"), "first context", &[])).is_err());
    assert_eq!(
        block_on(inbox.enqueue(input("first"), "first context", &[])).unwrap(),
        input("first")
    );
    assert!(block_on(inbox.enqueue(input("first"), "different", &[])).is_err());
    block_on(inbox.enqueue(input("second"), "second context", &[])).unwrap();
    let restored = WorkerInbox::new(store, id());
    let state = block_on(restored.reconnect()).unwrap();
    assert_eq!(state.inputs().len(), 2);
    assert_eq!(state.pending_inputs().count(), 2);
}

#[test]
fn no_early_or_duplicate_model_request_precedes_confirmed_claim() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold]);
    store.fail_next_claim_after_write();
    let claim_request = request("worker-a", None);
    assert!(
        block_on(WorkerSession::claim(
            runtime(model.clone(), Effect::new(false), scheduler.clone()),
            store.clone(),
            claim_request.clone()
        ))
        .is_err()
    );
    assert!(model.requests.lock().unwrap().is_empty());
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        claim_request,
    ))
    .unwrap();
    let mut task = block_on(worker.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    assert!(matches!(block_on(worker.run()), Err(WorkerError::Busy)));
    assert_eq!(model.requests.lock().unwrap().len(), 1);
    assert_eq!(block_on(worker.settlement()).unwrap(), None);
}

#[test]
fn successor_claim_fences_the_predecessor_before_any_successor_announcement() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold]);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store.clone(),
        request("worker-a", None),
    ))
    .unwrap();
    let mut task = block_on(worker.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    block_on(store.claim(request("worker-b", Some(worker.claim_receipt().epoch())))).unwrap();
    assert!(matches!(
        poll(&mut task),
        Poll::Ready(Err(WorkerError::Handoff(HandoffError::Fenced)))
    ));
    assert_eq!(model.requests.lock().unwrap().len(), 1);
    assert!(block_on(inbox.reconnect()).unwrap().history().is_empty());
}

#[derive(Default)]
struct Events(RefCell<Vec<SessionEvent>>);
impl SessionObserver for Events {
    fn observe(&self, _: &SessionId, _: TurnId, event: SessionEvent) {
        self.0.borrow_mut().push(event);
    }
}

#[test]
fn takeover_inside_a_stream_poll_discards_its_event_before_same_poll_effects() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), []);
    let effect = Effect::new(false);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), effect.clone(), scheduler),
        store,
        request("worker-a", None),
    ))
    .unwrap();
    model.replies.lock().unwrap().push_back(Reply::Takeover(request(
        "worker-b",
        Some(worker.claim_receipt().epoch()),
    )));
    let events = Rc::new(Events::default());
    block_on(worker.observe(events.clone()));
    let mut task = block_on(worker.run()).unwrap();
    assert!(matches!(
        poll(&mut task),
        Poll::Ready(Err(WorkerError::Handoff(HandoffError::Fenced)))
    ));
    assert!(!format!("{:?}", events.0.borrow()).contains("stale"));
    assert_eq!(effect.calls.load(Ordering::SeqCst), 0);
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}

#[test]
fn deadline_wakes_and_stops_a_pending_provider_open_without_another_model_poll() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold]);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store,
        request("worker-a", None),
    ))
    .unwrap();
    let mut task = block_on(worker.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    scheduler.deadline();
    assert!(matches!(poll(&mut task), Poll::Ready(Ok(Settlement::Cutoff))));
    assert_eq!(model.requests.lock().unwrap().len(), 1);
    assert_eq!(block_on(worker.settlement()).unwrap(), Some(Settlement::Cutoff));
}

#[test]
fn terminal_failure_retry_reads_its_durable_receipt_without_a_missing_stream_wait() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    block_on(inbox.enqueue(input("second"), "second", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Failure]);
    let claim_request = request("worker-a", None);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        claim_request.clone(),
    ))
    .unwrap();
    assert_eq!(block_on(block_on(worker.run()).unwrap()).unwrap(), Settlement::Failed);
    let retried = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        claim_request,
    ))
    .unwrap();
    assert_eq!(block_on(block_on(retried.run()).unwrap()).unwrap(), Settlement::Failed);
    assert_eq!(model.requests.lock().unwrap().len(), 1);
    let successor = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        request("worker-b", Some(worker.claim_receipt().epoch())),
    ))
    .unwrap();
    assert_eq!(
        block_on(block_on(successor.run()).unwrap()).unwrap(),
        Settlement::Completed
    );
    assert_eq!(block_on(inbox.reconnect()).unwrap().pending_inputs().count(), 0);
    assert_eq!(model.requests.lock().unwrap().len(), 2);
    scheduler.deadline();
    let expired_retry = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        request("worker-a", None),
    ))
    .unwrap();
    assert_eq!(
        block_on(block_on(expired_retry.run()).unwrap()).unwrap(),
        Settlement::Failed
    );
    assert_eq!(model.requests.lock().unwrap().len(), 2);
}

#[test]
fn already_admitted_external_effect_may_outlive_takeover_but_is_answered_once_without_replay() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first context", &[])).unwrap();
    let model = Model::new(
        store.clone(),
        [Reply::Complete(vec![effect_call()]), Reply::Complete(Vec::new())],
    );
    let effect = Effect::new(true);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), effect.clone(), scheduler.clone()),
        store.clone(),
        request("worker-a", None),
    ))
    .unwrap();
    let mut task = block_on(worker.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    let original = block_on(inbox.reconnect())
        .unwrap()
        .open_turn()
        .unwrap()
        .checkpoint()
        .authority
        .clone();
    let next_runtime = runtime(model.clone(), effect.clone(), scheduler);
    next_runtime.active.settings_mut().model = ModelId::new("replacement-model").unwrap();
    let successor = block_on(WorkerSession::claim(
        next_runtime,
        store,
        request("worker-b", Some(worker.claim_receipt().epoch())),
    ))
    .unwrap();
    assert!(matches!(
        poll(&mut task),
        Poll::Ready(Err(WorkerError::Handoff(HandoffError::Fenced)))
    ));
    assert_eq!(
        block_on(inbox.reconnect())
            .unwrap()
            .open_turn()
            .unwrap()
            .checkpoint()
            .authority,
        original
    );
    assert_eq!(
        block_on(block_on(successor.run()).unwrap()).unwrap(),
        Settlement::Completed
    );
    assert_eq!(effect.calls.load(Ordering::SeqCst), 1);
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests[1].model, original.model);
    let messages = format!("{:?}", requests[1].messages);
    assert!(messages.contains("first context"));
    assert!(messages.contains("may have executed"));
    drop(requests);
    let state = block_on(inbox.reconnect()).unwrap();
    let execution = state.history()[0].execution().unwrap();
    assert_eq!(
        execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .filter(|result| result.call == effect_call().id)
            .count(),
        1
    );
    assert!(
        execution.tool_steps[0].tool_results[0]
            .output
            .contains("not automatically replayed")
    );
    let replay = block_on(inbox.events_after(
        &SessionId::new("worker-events").unwrap(),
        None,
        crate::durable_event_replay::ReplayLimit::default(),
    ))
    .unwrap();
    assert!(matches!(replay.events[0].event, SessionEvent::ToolStarted { .. }));
    assert!(matches!(
        replay.events[1].event,
        SessionEvent::ToolFinished {
            outcome: trogonai_harness_types::ToolOutcomeKind::Failed,
            ..
        }
    ));
    assert!(matches!(replay.events[2].event, SessionEvent::TextChunk { .. }));
    assert!(matches!(replay.events[3].event, SessionEvent::TurnFinished { .. }));
    assert_eq!(replay.events.len(), 4);
}

#[test]
fn engine_stop_budget_is_terminal_and_does_not_discard_the_next_queued_prompt() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    block_on(inbox.enqueue(input("second"), "second", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold, Reply::Hold, Reply::Hold]);
    let mut predecessor = None;
    for name in ["worker-a", "worker-b", "worker-c"] {
        let worker = block_on(WorkerSession::claim(
            runtime(model.clone(), Effect::new(false), scheduler.clone()),
            store.clone(),
            request(name, predecessor),
        ))
        .unwrap();
        let mut task = block_on(worker.run()).unwrap();
        assert!(poll(&mut task).is_pending());
        block_on(worker.engine_stop()).unwrap();
        drop(task);
        predecessor = Some(worker.claim_receipt().epoch());
    }
    let terminal = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        request("worker-d", predecessor),
    ))
    .unwrap();
    assert!(!terminal.claim_receipt().can_execute());
    assert_eq!(block_on(block_on(terminal.run()).unwrap()).unwrap(), Settlement::Failed);
    assert_eq!(model.requests.lock().unwrap().len(), 3);
    assert!(block_on(inbox.reconnect()).unwrap().open_turn().is_none());
    let next = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        request("worker-e", Some(terminal.claim_receipt().epoch())),
    ))
    .unwrap();
    assert_eq!(block_on(block_on(next.run()).unwrap()).unwrap(), Settlement::Completed);
    assert_eq!(block_on(inbox.reconnect()).unwrap().pending_inputs().count(), 0);
}

#[test]
fn queued_contexts_and_reconnect_history_remain_in_model_order_across_worker_restarts() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first context", &[])).unwrap();
    let model = Model::new(
        store.clone(),
        [Reply::Hold, Reply::Complete(Vec::new()), Reply::Complete(Vec::new())],
    );
    let first = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        request("worker-a", None),
    ))
    .unwrap();
    let mut task = block_on(first.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    block_on(inbox.enqueue(input("second"), "second context", &[])).unwrap();
    let pending = block_on(inbox.reconnect()).unwrap();
    assert_eq!(pending.open_turn().unwrap().checkpoint().user.text, "first context");
    assert_eq!(pending.pending_inputs().count(), 1);
    block_on(first.engine_stop()).unwrap();
    drop(task);
    let resume = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        request("worker-b", Some(first.claim_receipt().epoch())),
    ))
    .unwrap();
    assert_eq!(
        block_on(block_on(resume.run()).unwrap()).unwrap(),
        Settlement::Completed
    );
    let session = SessionId::new("worker-events").unwrap();
    let prefix =
        block_on(inbox.events_after(&session, None, crate::durable_event_replay::ReplayLimit::default())).unwrap();
    assert_eq!(prefix.events.len(), 2);
    assert!(matches!(prefix.events[0].event, SessionEvent::TextChunk { .. }));
    assert!(matches!(prefix.events[1].event, SessionEvent::TurnFinished { .. }));
    let mut journal = block_on(trogonai_harness_agent::portable_journal::Journal::open(
        store.clone(),
        id(),
    ))
    .unwrap();
    block_on(journal.snapshot()).unwrap();
    let next = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        request("worker-c", Some(resume.claim_receipt().epoch())),
    ))
    .unwrap();
    assert_eq!(block_on(block_on(next.run()).unwrap()).unwrap(), Settlement::Completed);
    let state = block_on(inbox.reconnect()).unwrap();
    assert_eq!(state.history()[0].user().unwrap().text, "first context");
    assert_eq!(state.history()[1].user().unwrap().text, "second context");
    let suffix = block_on(inbox.events_after(
        &session,
        Some(&prefix.cursor),
        crate::durable_event_replay::ReplayLimit::default(),
    ))
    .unwrap();
    assert_eq!(suffix.events.len(), 2);
    assert_eq!(suffix.events[0].seq.get(), prefix.cursor.sequence().get() + 1);
    assert!(matches!(suffix.events[0].event, SessionEvent::TextChunk { .. }));
    assert!(matches!(suffix.events[1].event, SessionEvent::TurnFinished { .. }));
    let requests = model.requests.lock().unwrap();
    assert!(!format!("{:?}", requests[0].messages).contains("second context"));
    assert!(!format!("{:?}", requests[1].messages).contains("second context"));
    let messages = format!("{:?}", requests[2].messages);
    assert!(messages.find("first context").unwrap() < messages.find("second context").unwrap());
}

#[test]
fn repeated_deadline_cutoffs_settle_terminally_without_polling_past_authority() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold, Reply::Hold, Reply::Hold]);
    let mut predecessor = None;
    for (index, name) in ["worker-a", "worker-b", "worker-c"].into_iter().enumerate() {
        let mut claim_request = request(name, predecessor);
        claim_request.deadline = UnixMillis::new((index as i64 + 1) * 1000);
        let worker = block_on(WorkerSession::claim(
            runtime(model.clone(), Effect::new(false), scheduler.clone()),
            store.clone(),
            claim_request,
        ))
        .unwrap();
        let mut task = block_on(worker.run()).unwrap();
        assert!(poll(&mut task).is_pending());
        scheduler.advance((index as i64 + 1) * 1000);
        assert!(matches!(poll(&mut task), Poll::Ready(Ok(Settlement::Cutoff))));
        predecessor = Some(worker.claim_receipt().epoch());
    }
    let mut claim_request = request("worker-d", predecessor);
    claim_request.deadline = UnixMillis::new(4000);
    let terminal = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        claim_request.clone(),
    ))
    .unwrap();
    assert_eq!(block_on(block_on(terminal.run()).unwrap()).unwrap(), Settlement::Failed);
    scheduler.advance(4000);
    let retry = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        claim_request,
    ))
    .unwrap();
    assert_eq!(block_on(block_on(retry.run()).unwrap()).unwrap(), Settlement::Failed);
    assert_eq!(model.requests.lock().unwrap().len(), 3);
    assert!(block_on(inbox.reconnect()).unwrap().open_turn().is_none());
}

struct AdmittedObserver {
    store: Arc<MemoryJournalStore>,
    successor: RefCell<Option<ClaimRequest>>,
    events: RefCell<Vec<SessionEvent>>,
}

impl SessionObserver for AdmittedObserver {
    fn observe(&self, _: &SessionId, _: TurnId, event: SessionEvent) {
        if let Some(request) = self.successor.borrow_mut().take() {
            block_on(self.store.claim(request)).unwrap();
        }
        self.events.borrow_mut().push(event);
    }
}

#[test]
fn already_admitted_observer_callback_may_publish_after_takeover_but_later_events_are_fenced() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Complete(Vec::new())]);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store.clone(),
        request("worker-a", None),
    ))
    .unwrap();
    let observer = Rc::new(AdmittedObserver {
        store,
        successor: RefCell::new(Some(request("worker-b", Some(worker.claim_receipt().epoch())))),
        events: RefCell::default(),
    });
    block_on(worker.observe(observer.clone()));
    let mut task = block_on(worker.run()).unwrap();
    assert!(matches!(
        poll(&mut task),
        Poll::Ready(Err(WorkerError::Handoff(HandoffError::Fenced)))
    ));
    assert_eq!(
        observer.events.borrow().len(),
        1,
        "the callback admitted before takeover can finish; no later predecessor callback may start"
    );
    assert!(model.requests.lock().unwrap().is_empty());
    assert!(block_on(inbox.reconnect()).unwrap().history().is_empty());
    assert!(
        block_on(inbox.events_after(
            &SessionId::new("worker-events").unwrap(),
            None,
            crate::durable_event_replay::ReplayLimit::default(),
        ))
        .unwrap()
        .events
        .is_empty(),
        "an admitted callback cannot extend the durable reconnect prefix after takeover"
    );
}

#[test]
fn takeover_during_dispatch_validation_prevents_a_new_irreversible_effect_in_the_same_poll() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Complete(vec![effect_call()])]);
    let effect = Effect::new(false);
    let worker = block_on(WorkerSession::claim(
        runtime(model, effect.clone(), scheduler),
        store.clone(),
        request("worker-a", None),
    ))
    .unwrap();
    *effect.takeover.lock().unwrap() = Some((2, store, request("worker-b", Some(worker.claim_receipt().epoch()))));
    let mut task = block_on(worker.run()).unwrap();
    assert!(matches!(
        poll(&mut task),
        Poll::Ready(Err(WorkerError::Handoff(HandoffError::Fenced)))
    ));
    assert_eq!(effect.validation_count.load(Ordering::SeqCst), 2);
    assert_eq!(effect.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn rejected_turn_admission_withdraws_only_its_input_and_retry_settles_without_a_stream() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    block_on(inbox.enqueue(input("second"), "second", &[])).unwrap();
    let model = Model::new(store.clone(), []);
    let mut unsupported = runtime(model.clone(), Effect::new(false), scheduler.clone());
    unsupported.handler = Rc::new(crate::prompt_seam::NoPromptHandler);
    let worker = block_on(WorkerSession::claim(
        unsupported,
        store.clone(),
        request("worker-a", None),
    ))
    .unwrap();
    assert_eq!(block_on(block_on(worker.run()).unwrap()).unwrap(), Settlement::Failed);
    assert_eq!(block_on(block_on(worker.run()).unwrap()).unwrap(), Settlement::Failed);
    let state = block_on(inbox.reconnect()).unwrap();
    assert_eq!(
        state.inputs()[0].disposition,
        trogonai_harness_agent::portable_journal::InputDisposition::Withdrawn
    );
    assert_eq!(state.pending_inputs().count(), 1);
    assert!(model.requests.lock().unwrap().is_empty());
    let successor = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        request("worker-b", Some(worker.claim_receipt().epoch())),
    ))
    .unwrap();
    assert_eq!(
        block_on(block_on(successor.run()).unwrap()).unwrap(),
        Settlement::Completed
    );
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}

#[test]
fn a_separate_retry_runtime_cannot_reissue_a_started_workers_model_request() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold]);
    let claim_request = request("worker-a", None);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        claim_request.clone(),
    ))
    .unwrap();
    let mut task = block_on(worker.run()).unwrap();
    assert!(poll(&mut task).is_pending());
    let retry = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        claim_request,
    ))
    .unwrap();
    assert!(matches!(block_on(retry.run()), Err(WorkerError::Busy)));
    assert_eq!(model.requests.lock().unwrap().len(), 1);
    assert_eq!(block_on(worker.settlement()).unwrap(), None);
    assert!(poll(&mut task).is_pending());
}

#[derive(Default)]
struct WakeCount(AtomicUsize);
impl std::task::Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn the_host_deadline_timer_wakes_a_worker_with_no_stream_activity() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold]);
    let worker = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store,
        request("worker-a", None),
    ))
    .unwrap();
    let mut task = block_on(worker.run()).unwrap();
    let wakes = Arc::new(WakeCount::default());
    let waker = std::task::Waker::from(wakes.clone());
    let mut cx = std::task::Context::from_waker(&waker);
    assert!(task.as_mut().poll(&mut cx).is_pending());
    scheduler.deadline();
    assert!(wakes.0.load(Ordering::SeqCst) > 0);
    assert!(matches!(
        task.as_mut().poll(&mut cx),
        Poll::Ready(Ok(Settlement::Cutoff))
    ));
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}

#[test]
fn repeated_terminal_cleanup_crashes_halt_execution_and_preserve_outage_inputs() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    block_on(inbox.enqueue(input("second"), "second", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold, Reply::Hold, Reply::Hold]);
    let mut predecessor = None;
    for name in ["worker-a", "worker-b", "worker-c"] {
        let worker = block_on(WorkerSession::claim(
            runtime(model.clone(), Effect::new(false), scheduler.clone()),
            store.clone(),
            request(name, predecessor),
        ))
        .unwrap();
        let mut task = block_on(worker.run()).unwrap();
        assert!(poll(&mut task).is_pending());
        block_on(worker.engine_stop()).unwrap();
        drop(task);
        predecessor = Some(worker.claim_receipt().epoch());
    }
    for name in ["cleanup-a", "cleanup-b"] {
        let claim_request = request(name, predecessor);
        store.fail_next_append();
        assert!(matches!(
            block_on(WorkerSession::claim(
                runtime(model.clone(), Effect::new(false), scheduler.clone()),
                store.clone(),
                claim_request.clone()
            )),
            Err(WorkerError::Journal(_))
        ));
        let terminal = block_on(store.claim_terminal(claim_request)).unwrap();
        assert!(!terminal.can_execute());
        predecessor = Some(terminal.epoch());
    }
    assert!(matches!(
        block_on(WorkerSession::claim(
            runtime(model.clone(), Effect::new(false), scheduler),
            store,
            request("cleanup-c", predecessor)
        )),
        Err(WorkerError::Handoff(HandoffError::RecoveryExhausted))
    ));
    assert_eq!(model.requests.lock().unwrap().len(), 3);
    block_on(inbox.enqueue(input("outage"), "queued while halted", &[])).unwrap();
    let state = block_on(inbox.reconnect()).unwrap();
    assert!(state.open_turn().is_some());
    assert_eq!(state.pending_inputs().count(), 2);
}

#[test]
fn terminal_cleanup_ack_loss_retry_never_withdraws_the_next_queued_prompt() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    block_on(inbox.enqueue(input("second"), "second", &[])).unwrap();
    let model = Model::new(store.clone(), [Reply::Hold, Reply::Hold, Reply::Hold]);
    let mut predecessor = None;
    for name in ["worker-a", "worker-b", "worker-c"] {
        let worker = block_on(WorkerSession::claim(
            runtime(model.clone(), Effect::new(false), scheduler.clone()),
            store.clone(),
            request(name, predecessor),
        ))
        .unwrap();
        let mut task = block_on(worker.run()).unwrap();
        assert!(poll(&mut task).is_pending());
        block_on(worker.engine_stop()).unwrap();
        drop(task);
        predecessor = Some(worker.claim_receipt().epoch());
    }
    let terminal_request = request("cleanup", predecessor);
    store.fail_next_append_after_write();
    assert!(
        block_on(WorkerSession::claim(
            runtime(model.clone(), Effect::new(false), scheduler.clone()),
            store.clone(),
            terminal_request.clone()
        ))
        .is_err()
    );
    let acknowledged_prefix = block_on(inbox.reconnect()).unwrap();
    assert!(acknowledged_prefix.open_turn().is_none());
    assert_eq!(acknowledged_prefix.pending_inputs().count(), 1);
    let retry = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        terminal_request,
    ))
    .unwrap();
    assert_eq!(block_on(block_on(retry.run()).unwrap()).unwrap(), Settlement::Failed);
    let state = block_on(inbox.reconnect()).unwrap();
    assert_eq!(state.pending_inputs().count(), 1);
    assert_eq!(state.pending_inputs().next().unwrap().input.id, input("second"));
    assert_eq!(state.history().len(), 1);
    assert_eq!(model.requests.lock().unwrap().len(), 3);
}

#[test]
fn failed_cleanup_ack_loss_retry_settles_without_restarting_the_engine_or_next_prompt() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    block_on(inbox.enqueue(input("second"), "second", &[])).unwrap();
    let model = Model::new(store.clone(), []);
    let mut unsupported = runtime(model.clone(), Effect::new(false), scheduler.clone());
    unsupported.handler = Rc::new(crate::prompt_seam::NoPromptHandler);
    let claim_request = request("worker-a", None);
    let worker = block_on(WorkerSession::claim(unsupported, store.clone(), claim_request.clone())).unwrap();
    let task = block_on(worker.run()).unwrap();
    store.fail_next_append_after_write();
    assert!(block_on(task).is_err());
    assert_eq!(block_on(inbox.reconnect()).unwrap().pending_inputs().count(), 1);
    let retry = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        claim_request,
    ))
    .unwrap();
    assert_eq!(block_on(block_on(retry.run()).unwrap()).unwrap(), Settlement::Failed);
    let state = block_on(inbox.reconnect()).unwrap();
    assert_eq!(state.pending_inputs().count(), 1);
    assert_eq!(state.pending_inputs().next().unwrap().input.id, input("second"));
    assert!(model.requests.lock().unwrap().is_empty());
}

#[test]
fn a_successor_inherits_failed_cleanup_without_running_the_next_queued_prompt() {
    let (scheduler, store, inbox) = fixture();
    block_on(inbox.enqueue(input("first"), "first", &[])).unwrap();
    block_on(inbox.enqueue(input("second"), "second", &[])).unwrap();
    let model = Model::new(store.clone(), []);
    let mut unsupported = runtime(model.clone(), Effect::new(false), scheduler.clone());
    unsupported.handler = Rc::new(crate::prompt_seam::NoPromptHandler);
    let worker = block_on(WorkerSession::claim(
        unsupported,
        store.clone(),
        request("worker-a", None),
    ))
    .unwrap();
    let task = block_on(worker.run()).unwrap();
    store.fail_next_append_after_write();
    assert!(block_on(task).is_err());
    let successor = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler.clone()),
        store.clone(),
        request("worker-b", Some(worker.claim_receipt().epoch())),
    ))
    .unwrap();
    assert_eq!(
        block_on(block_on(successor.run()).unwrap()).unwrap(),
        Settlement::Failed
    );
    assert_eq!(block_on(inbox.reconnect()).unwrap().pending_inputs().count(), 1);
    assert!(model.requests.lock().unwrap().is_empty());
    let next = block_on(WorkerSession::claim(
        runtime(model.clone(), Effect::new(false), scheduler),
        store,
        request("worker-c", Some(successor.claim_receipt().epoch())),
    ))
    .unwrap();
    assert_eq!(block_on(block_on(next.run()).unwrap()).unwrap(), Settlement::Completed);
    assert_eq!(model.requests.lock().unwrap().len(), 1);
}
