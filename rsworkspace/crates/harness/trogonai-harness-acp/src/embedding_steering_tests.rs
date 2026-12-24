use super::*;
use futures_executor::block_on;
use futures_util::StreamExt;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_agent::portable_journal::InputDisposition;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_contracts::tool::{
    PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_types::{FinishReason, Message, ProviderCompletion, ToolCall, ToolCallId, ToolName};

struct Reply {
    before: Vec<StreamEvent>,
    gate: CancelToken,
    after: Vec<StreamEvent>,
}

impl Reply {
    fn stalling(text: &str) -> Self {
        Self::gated(text, CancelToken::new(), Vec::new())
    }

    fn gated(text: &str, gate: CancelToken, after: Vec<StreamEvent>) -> Self {
        Self {
            before: vec![StreamEvent::Content(text.to_owned())],
            gate,
            after,
        }
    }

    fn answering(text: &str) -> Self {
        let gate = CancelToken::new();
        gate.cancel();
        Self {
            before: Vec::new(),
            gate,
            after: vec![StreamEvent::Content(text.to_owned()), finished(Some(text), Vec::new())],
        }
    }

    fn calling(call: ToolCall, gate: CancelToken) -> Self {
        Self {
            before: vec![
                StreamEvent::ToolCallStarted {
                    id: call.id.clone(),
                    name: call.name.clone(),
                },
                StreamEvent::ToolArguments {
                    id: call.id.clone(),
                    chunk: call.arguments_json.clone(),
                },
            ],
            gate,
            after: vec![finished(None, vec![call])],
        }
    }
}

fn finished(content: Option<&str>, calls: Vec<ToolCall>) -> StreamEvent {
    StreamEvent::Finished(Box::new(ProviderCompletion {
        finish_reason: Some(if calls.is_empty() {
            FinishReason::Stop
        } else {
            FinishReason::ToolCalls
        }),
        content: content.map(str::to_owned),
        tool_calls: calls,
        ..ProviderCompletion::default()
    }))
}

struct Model {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl Model {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| format!("{:?}", request.messages))
            .collect()
    }

    fn assistant_text_sent(&self, request: usize) -> Vec<String> {
        self.requests.lock().unwrap()[request]
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::Assistant { content, .. } => content.clone(),
                _ => None,
            })
            .collect()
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
            .unwrap_or_else(|| Reply::answering("done"));
        let Reply { before, gate, after } = reply;
        let after = futures_util::stream::once(async move {
            gate.cancelled().await;
            futures_util::stream::iter(after.into_iter().map(Ok))
        })
        .flatten();
        Ok(Box::pin(
            futures_util::stream::iter(before.into_iter().map(Ok)).chain(after),
        ))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

struct Probe {
    spec: ToolSpec,
    calls: AtomicUsize,
    gate: CancelToken,
}

impl Probe {
    fn new(gate: CancelToken) -> Arc<Self> {
        Arc::new(Self {
            spec: ToolSpec {
                name: ToolName::new("probe").unwrap(),
                description: "Wait for the fixture to release it".to_owned(),
                input_schema: serde_json::json!({"type":"object"}),
                risk: ToolRisk::Irreversible,
                permission_target: PermissionTarget::default(),
                permission_category: None,
            },
            calls: AtomicUsize::new(0),
            gate,
        })
    }
}

#[async_trait::async_trait(?Send)]
impl Tool for Probe {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _: serde_json::Value, _: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.gate.cancelled().await;
        Ok(ToolOutcome::text("probe finished"))
    }
}

fn probe_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("probe-1").unwrap(),
        ToolName::new("probe").unwrap(),
        "{}".to_owned(),
    )
}

fn released() -> CancelToken {
    let gate = CancelToken::new();
    gate.cancel();
    gate
}

fn steering_runtime(
    provider: Arc<Model>,
    probe: Arc<Probe>,
) -> SessionRuntime<trogonai_harness_host::memory::OfflineTransport> {
    let runtime = tests::runtime_with_handler(Rc::new(crate::prompt::handle_prompt::AcpPromptHandler));
    {
        let mut state = block_on(runtime.state.lock());
        state.connection.borrow_mut().workspace_root = Some(runtime.active.settings().workspace_root.clone());
        let cfg = Rc::get_mut(&mut state.cfg).unwrap();
        cfg.stream_provider = Some(provider);
        cfg.allow_native_tools = true;
        cfg.tool_registry = trogonai_harness_tooling::Registry::new().with(probe).unwrap();
    }
    runtime.active.settings_mut().permission_mode = trogonai_harness_contracts::PermissionMode::Auto;
    runtime.active.settings_mut().permission_rules = trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
        trogonai_harness_permissions::rule::PermissionRule::new(
            "probe",
            "*",
            trogonai_harness_contracts::PermissionAction::Allow,
        ),
    ]);
    block_on(runtime.attach_journal(
        Arc::new(MemoryJournalStore::default()),
        JournalId::new("steering").unwrap(),
    ))
    .unwrap();
    runtime
}

fn steer(
    runtime: &SessionRuntime<trogonai_harness_host::memory::OfflineTransport>,
    id: &str,
    text: &str,
) -> Disposition {
    block_on(runtime.steer_durable(id, text, &[])).disposition
}

fn disposition(
    runtime: &SessionRuntime<trogonai_harness_host::memory::OfflineTransport>,
    id: &str,
) -> InputDisposition {
    block_on(runtime.journal_state())
        .unwrap()
        .inputs()
        .iter()
        .find(|input| input.input.id.as_str() == format!("steer/{id}"))
        .unwrap()
        .disposition
}

fn poll_once(task: &mut TurnTask) {
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(task.as_mut().poll(&mut context).is_pending());
}

fn bound_call(runtime: &SessionRuntime<trogonai_harness_host::memory::OfflineTransport>, id: &str) -> Option<u32> {
    runtime
        .active
        .steering
        .snapshot()
        .into_iter()
        .find(|receipt| receipt.message_id == id)
        .and_then(|receipt| receipt.model_call_index)
}

#[test]
fn a_steer_while_the_reply_streams_cuts_it_short_and_the_turn_continues() {
    let model = Model::new([Reply::stalling("half an answer"), Reply::answering("done")]);
    let runtime = steering_runtime(model.clone(), Probe::new(released()));
    let (_, task) = block_on(runtime.prompt("one", "explain", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);

    assert_eq!(steer(&runtime, "guide", "focus on the tests"), Disposition::Accepted);
    block_on(task);

    let requests = model.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(!requests[0].contains("focus on the tests"));
    assert!(requests[1].contains("focus on the tests"));
    assert_eq!(model.assistant_text_sent(1), vec!["half an answer".to_owned()]);
    assert_eq!(
        runtime.observed.finished_outcome.get(),
        Some(TurnPresentationOutcome::Completed)
    );
    assert_eq!(bound_call(&runtime, "guide"), Some(2));
    assert_eq!(disposition(&runtime, "guide"), InputDisposition::Placed);
}

#[test]
fn a_steer_after_a_tool_call_is_announced_waits_for_the_next_model_call() {
    let reply_gate = CancelToken::new();
    let probe = Probe::new(released());
    let model = Model::new([
        Reply::calling(probe_call(), reply_gate.clone()),
        Reply::answering("done"),
    ]);
    let runtime = steering_runtime(model.clone(), probe.clone());
    let (_, task) = block_on(runtime.prompt("one", "run the probe", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);

    assert_eq!(steer(&runtime, "guide", "check the output"), Disposition::Accepted);
    poll_once(&mut task);
    assert_eq!(model.requests().len(), 1);
    reply_gate.cancel();
    block_on(task);

    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);
    let requests = model.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[1].contains("probe finished"));
    assert!(requests[1].contains("check the output"));
    assert_eq!(bound_call(&runtime, "guide"), Some(2));
    assert_eq!(
        runtime.observed.finished_outcome.get(),
        Some(TurnPresentationOutcome::Completed)
    );
}

#[test]
fn a_steer_while_tools_run_is_placed_at_the_next_model_call() {
    let tool_gate = CancelToken::new();
    let probe = Probe::new(tool_gate.clone());
    let model = Model::new([Reply::calling(probe_call(), released()), Reply::answering("done")]);
    let runtime = steering_runtime(model.clone(), probe.clone());
    let (_, task) = block_on(runtime.prompt("one", "run the probe", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);
    assert_eq!(probe.calls.load(Ordering::SeqCst), 1);

    assert_eq!(steer(&runtime, "guide", "check the output"), Disposition::Accepted);
    tool_gate.cancel();
    block_on(task);

    let requests = model.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[1].contains("probe finished"));
    assert!(requests[1].contains("check the output"));
    assert_eq!(bound_call(&runtime, "guide"), Some(2));
    assert_eq!(
        runtime.observed.finished_outcome.get(),
        Some(TurnPresentationOutcome::Completed)
    );
}

#[test]
fn steers_in_one_model_call_share_a_single_interrupt_and_continuation() {
    let model = Model::new([
        Reply::stalling("half an answer"),
        Reply::answering("done"),
        Reply::answering("unused"),
    ]);
    let runtime = steering_runtime(model.clone(), Probe::new(released()));
    let (_, task) = block_on(runtime.prompt("one", "explain", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);

    for (id, text) in [("first", "focus on the tests"), ("second", "and the docs")] {
        assert_eq!(steer(&runtime, id, text), Disposition::Accepted);
    }
    block_on(task);

    let requests = model.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(requests[1].contains("focus on the tests"));
    assert!(requests[1].contains("and the docs"));
    assert_eq!(bound_call(&runtime, "first"), Some(2));
    assert_eq!(bound_call(&runtime, "second"), Some(2));
}

#[test]
fn a_user_cancel_wins_over_a_pending_steer_interrupt() {
    let model = Model::new([Reply::stalling("half an answer"), Reply::answering("done")]);
    let runtime = steering_runtime(model.clone(), Probe::new(released()));
    let (_, task) = block_on(runtime.prompt("one", "explain", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);

    assert_eq!(steer(&runtime, "guide", "focus on the tests"), Disposition::Accepted);
    assert_eq!(block_on(runtime.cancel("stop")).disposition, Disposition::Accepted);
    block_on(task);

    assert_eq!(model.requests().len(), 1);
    assert_eq!(
        runtime.observed.finished_outcome.get(),
        Some(TurnPresentationOutcome::Interrupted)
    );
    assert_eq!(bound_call(&runtime, "guide"), None);
    assert_eq!(disposition(&runtime, "guide"), InputDisposition::TurnEnded);
}

#[test]
fn a_user_cancel_while_tools_run_leaves_a_waiting_steer_unplaced() {
    let tool_gate = CancelToken::new();
    let probe = Probe::new(tool_gate.clone());
    let model = Model::new([Reply::calling(probe_call(), released()), Reply::answering("done")]);
    let runtime = steering_runtime(model.clone(), probe);
    let (_, task) = block_on(runtime.prompt("one", "run the probe", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);

    assert_eq!(steer(&runtime, "guide", "check the output"), Disposition::Accepted);
    assert_eq!(block_on(runtime.cancel("stop")).disposition, Disposition::Accepted);
    tool_gate.cancel();
    block_on(task);

    assert_eq!(model.requests().len(), 1);
    assert_eq!(
        runtime.observed.finished_outcome.get(),
        Some(TurnPresentationOutcome::Interrupted)
    );
    assert_eq!(bound_call(&runtime, "guide"), None);
    assert_eq!(disposition(&runtime, "guide"), InputDisposition::TurnEnded);
}

#[test]
fn a_reply_that_finishes_before_the_interrupt_is_seen_keeps_its_own_ending() {
    let reply_gate = CancelToken::new();
    let model = Model::new([
        Reply::gated(
            "a whole answer",
            reply_gate.clone(),
            vec![finished(Some("a whole answer"), Vec::new())],
        ),
        Reply::answering("done"),
    ]);
    let runtime = steering_runtime(model.clone(), Probe::new(released()));
    let (_, task) = block_on(runtime.prompt("one", "explain", &[]));
    let mut task = task.unwrap();
    poll_once(&mut task);

    assert_eq!(steer(&runtime, "guide", "focus on the tests"), Disposition::Accepted);
    reply_gate.cancel();
    block_on(task);

    let requests = model.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert_eq!(model.assistant_text_sent(1), vec!["a whole answer".to_owned()]);
    assert!(requests[1].contains("focus on the tests"));
    assert_eq!(
        runtime.observed.finished_outcome.get(),
        Some(TurnPresentationOutcome::Completed)
    );
}
