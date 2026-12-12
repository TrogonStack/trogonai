//! End-to-end coverage of the turn loop.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;

use trogonai_harness_agent::{Agent, AgentError, AgentEvent, TurnLimit};
use trogonai_harness_contracts::{
    AllowAll, DenialReason, EventStream, PermissionDecision, PermissionGate, ProviderError, ProviderRequest,
    StreamEvent, StreamProvider, ToolAdvertisement, ToolContext, ToolSpec, TurnOutcome, denial_reason,
    is_permission_denied,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_tooling::{Dispatcher, Registry};
use trogonai_harness_types::{FinishReason, Message, ModelId, SessionId, ToolCall, ToolCallId, ToolName, ToolStatus};

/// A provider that replays a fixed script, one entry per turn.
struct ScriptedProvider {
    turns: Mutex<std::vec::IntoIter<TurnOutcome>>,
    seen: Mutex<Vec<ProviderRequest>>,
}

impl ScriptedProvider {
    fn new(turns: Vec<TurnOutcome>) -> Self {
        Self {
            turns: Mutex::new(turns.into_iter()),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<ProviderRequest> {
        self.seen.lock().expect("requests poisoned").clone()
    }
}

#[async_trait]
impl StreamProvider for ScriptedProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.seen.lock().expect("requests poisoned").push(request);
        let outcome = self
            .turns
            .lock()
            .expect("script poisoned")
            .next()
            .ok_or_else(|| ProviderError::Malformed("script exhausted".into()))?;

        let mut events: Vec<Result<StreamEvent, ProviderError>> = Vec::new();
        if let Some(content) = &outcome.content {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(outcome))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![model()])
    }
}

fn model() -> ModelId {
    ModelId::new("anthropic/claude-opus-5").expect("static model")
}

fn call(id: &str, tool: &str, args: serde_json::Value) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        ToolName::new(tool).expect("tool"),
        args.to_string(),
    )
}

fn finished(content: &str) -> TurnOutcome {
    TurnOutcome {
        finish_reason: Some(FinishReason::Stop),
        content: Some(content.into()),
        ..TurnOutcome::default()
    }
}

fn calling(calls: Vec<ToolCall>) -> TurnOutcome {
    TurnOutcome {
        finish_reason: Some(FinishReason::ToolCalls),
        tool_calls: calls,
        ..TurnOutcome::default()
    }
}

struct Harness {
    agent: Agent,
    context: ToolContext,
    files: MemoryFileSystem,
    provider: Arc<ScriptedProvider>,
}

// A write through this minimal loop has no stage to be approved in, so the
// claims that a write reaches the host and that a path escaping the workspace
// is refused without touching it are held on the production turn instead:
// `file_task_acceptance_tests.rs`'s
// `a_write_creates_a_new_file_and_missing_parents_inside_the_permitted_root`,
// `traversal_below_an_allowed_directory_cannot_create_outside_the_root` and
// `an_absolute_outside_write_cannot_create_a_file_or_its_missing_parents`.
fn harness_with(turns: Vec<TurnOutcome>, files: MemoryFileSystem, gate: Arc<dyn PermissionGate>) -> Harness {
    // The root has to be a directory that is there. A create target resolves by
    // walking up to its nearest existing ancestor, and a workspace whose own
    // root does not exist has none, so a write lands nowhere for a reason that
    // has nothing to do with the tool.
    let files = files.with_directory("/work");
    let host = memory_host(files.clone());
    let mut registry = Registry::new();
    // The real components, reading and writing the memory filesystem.
    assert!(
        trogonai_harness_tool_roles::test_components::register_file_tools(
            &mut registry,
            &["read_file", "write_file", "list_files"],
            Path::new("/work"),
            Arc::new(files.clone()),
            Arc::new(files.clone()),
        ),
        "the file tools are components; run mise run harness:components"
    );

    let provider = Arc::new(ScriptedProvider::new(turns));
    let dispatcher = Rc::new(Dispatcher::new(registry, gate));
    let agent = Agent::new(provider.clone(), dispatcher, model());

    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host,
        session_id: SessionId::new("s1").expect("id"),
        call_id: ToolCallId::new("pending").expect("id"),
        mode: trogonai_harness_contracts::PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: None,
    };

    Harness {
        agent,
        context,
        files,
        provider,
    }
}

fn harness(turns: Vec<TurnOutcome>, files: MemoryFileSystem) -> Harness {
    harness_with(turns, files, Arc::new(AllowAll))
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_prompt_with_no_tool_calls_ends_in_one_turn() {
    let h = harness(vec![finished("hello there")], MemoryFileSystem::new());
    let report = block_on(h.agent.run(vec![Message::user("hi")], &h.context, |_| {})).expect("turn succeeds");

    assert_eq!(report.turns, 1);
    assert_eq!(report.content.as_deref(), Some("hello there"));
    assert_eq!(report.messages.len(), 2, "the prompt plus the reply");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_tool_call_runs_and_feeds_its_result_back() {
    let files = MemoryFileSystem::new().with_file("/work/a.txt", "file body");
    let h = harness(
        vec![
            calling(vec![call("c1", "read_file", serde_json::json!({"path": "a.txt"}))]),
            finished("the file says: file body"),
        ],
        files,
    );

    let report = block_on(h.agent.run(vec![Message::user("read a.txt")], &h.context, |_| {})).expect("turn succeeds");

    assert_eq!(report.turns, 2);
    let result = report
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult { content, status, .. } => Some((content.clone(), *status)),
            _ => None,
        })
        .expect("a tool result was appended");
    assert_eq!(
        result.0, "<path>a.txt</path>\n<content>\n1: file body\n</content>",
        "the tool's own envelope reaches the model unaltered by the loop"
    );
    assert_eq!(result.1, ToolStatus::Success);

    // The second request must carry the tool result, or the model is answering
    // without having seen it.
    let second = &h.provider.requests()[1];
    assert!(
        second.messages.iter().any(|m| matches!(m, Message::ToolResult { .. })),
        "the follow-up turn includes the tool result"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_denying_gate_stops_the_tool_but_not_the_turn() {
    struct DenyWrites;

    impl ToolAdvertisement for DenyWrites {}

    #[async_trait]
    impl PermissionGate for DenyWrites {
        async fn evaluate(
            &self,
            spec: &ToolSpec,
            _requires_approval: bool,
            _arguments: &serde_json::Value,
            _context: &ToolContext,
        ) -> PermissionDecision {
            if spec.name.as_str() == "write_file" {
                PermissionDecision::policy_denied("writes are disabled in this session")
            } else {
                PermissionDecision::allow("read-only tools are permitted")
            }
        }
    }

    let h = harness_with(
        vec![
            calling(vec![call(
                "c1",
                "write_file",
                serde_json::json!({"path": "out.txt", "content": "x"}),
            )]),
            finished("understood"),
        ],
        MemoryFileSystem::new(),
        Arc::new(DenyWrites),
    );

    let report = block_on(h.agent.run(vec![Message::user("write")], &h.context, |_| {}))
        .expect("a denial does not abort the turn");

    let (content, status) = report
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult { content, status, .. } => Some((content.clone(), *status)),
            _ => None,
        })
        .expect("a tool result was appended");
    assert_eq!(status, ToolStatus::Denied);
    assert!(is_permission_denied(&content), "{content}");
    assert_eq!(denial_reason(&content), Some(DenialReason::PolicyDenied));
    assert!(h.files.paths().is_empty(), "the write never happened");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_unresolved_ask_is_treated_as_denied() {
    struct AlwaysAsk;

    impl ToolAdvertisement for AlwaysAsk {}

    #[async_trait]
    impl PermissionGate for AlwaysAsk {
        async fn evaluate(
            &self,
            _spec: &ToolSpec,
            _requires_approval: bool,
            _arguments: &serde_json::Value,
            _context: &ToolContext,
        ) -> PermissionDecision {
            PermissionDecision::Ask {
                reason: "needs confirmation".into(),
                suggested_grants: Vec::new(),
            }
        }
    }

    let h = harness_with(
        vec![
            calling(vec![call(
                "c1",
                "write_file",
                serde_json::json!({"path": "out.txt", "content": "x"}),
            )]),
            finished("ok"),
        ],
        MemoryFileSystem::new(),
        Arc::new(AlwaysAsk),
    );

    let report = block_on(h.agent.run(vec![Message::user("write")], &h.context, |_| {})).expect("turn completes");

    let status = report
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult { status, .. } => Some(*status),
            _ => None,
        })
        .expect("a tool result was appended");
    assert_eq!(
        status,
        ToolStatus::Denied,
        "an Ask nobody answered must not fall through to allowed"
    );
    assert!(h.files.paths().is_empty());
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_unknown_tool_is_reported_to_the_model_with_the_available_names() {
    let h = harness(
        vec![
            calling(vec![call("c1", "teleport", serde_json::json!({}))]),
            finished("I will use a real tool"),
        ],
        MemoryFileSystem::new(),
    );

    let report = block_on(h.agent.run(vec![Message::user("go")], &h.context, |_| {})).expect("turn completes");

    let content = report
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("a tool result was appended");
    assert!(content.contains("unknown tool teleport"), "got: {content}");
    assert!(
        content.contains("list_files, read_file, write_file"),
        "names are listed: {content}"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn malformed_arguments_are_reported_rather_than_panicking() {
    let bad = ToolCall::local(
        ToolCallId::new("c1").expect("id"),
        ToolName::new("read_file").expect("tool"),
        "{\"path\":".into(),
    );
    let h = harness(vec![calling(vec![bad]), finished("retrying")], MemoryFileSystem::new());

    let report = block_on(h.agent.run(vec![Message::user("read")], &h.context, |_| {})).expect("turn completes");

    let (content, status) = report
        .messages
        .iter()
        .find_map(|message| match message {
            Message::ToolResult { content, status, .. } => Some((content.clone(), *status)),
            _ => None,
        })
        .expect("a tool result was appended");
    assert_eq!(status, ToolStatus::Error);
    assert!(content.contains("not valid JSON"), "got: {content}");
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn the_turn_budget_stops_a_model_that_never_finishes() {
    let looping: Vec<TurnOutcome> = (0..10)
        .map(|i| calling(vec![call(&format!("c{i}"), "list_files", serde_json::json!({}))]))
        .collect();
    let files = MemoryFileSystem::new().with_file("/work/a.txt", "x");
    let h = harness(looping, files);

    let error = block_on(h.agent.with_turn_limit(TurnLimit::new(3)).run(
        vec![Message::user("loop")],
        &h.context,
        |_| {},
    ))
    .expect_err("the budget is enforced");

    assert!(matches!(error, AgentError::TurnBudgetExhausted(3)));
}

#[test]
fn a_truncated_stream_is_an_error_not_an_empty_turn() {
    struct Truncating;

    #[async_trait]
    impl StreamProvider for Truncating {
        async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
            Ok(Box::pin(futures_util::stream::iter(vec![Ok(StreamEvent::Content(
                "partial".into(),
            ))])))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }
    }

    let host = memory_host(MemoryFileSystem::new());
    let dispatcher = Rc::new(Dispatcher::new(Registry::new(), Arc::new(AllowAll)));
    let agent = Agent::new(Arc::new(Truncating), dispatcher, model());
    let context = ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host,
        session_id: SessionId::new("s1").expect("id"),
        call_id: ToolCallId::new("pending").expect("id"),
        mode: trogonai_harness_contracts::PermissionMode::Yolo,
        workspace_roots: vec![PathBuf::from("/work")],
        home: None,
        tool_result_store: None,
    };

    let error = block_on(agent.run(vec![Message::user("hi")], &context, |_| {}))
        .expect_err("a stream without Finished is malformed");
    assert!(matches!(error, AgentError::Provider(ProviderError::Malformed(_))));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn events_report_the_whole_turn_in_order() {
    let files = MemoryFileSystem::new().with_file("/work/a.txt", "body");
    let h = harness(
        vec![
            calling(vec![call("c1", "read_file", serde_json::json!({"path": "a.txt"}))]),
            finished("all done"),
        ],
        files,
    );

    let seen = Mutex::new(Vec::new());
    block_on(h.agent.run(vec![Message::user("read")], &h.context, |event| {
        seen.lock().expect("events poisoned").push(event);
    }))
    .expect("turn succeeds");

    let events = seen.into_inner().expect("events poisoned");
    let read = ToolName::new("read_file").expect("tool");
    assert_eq!(
        events,
        vec![
            AgentEvent::TurnCompleted { turn: 1 },
            AgentEvent::ToolStarted { name: read.clone() },
            AgentEvent::ToolFinished {
                name: read,
                status: ToolStatus::Success
            },
            AgentEvent::Content("all done".into()),
            AgentEvent::TurnCompleted { turn: 2 },
        ]
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn only_available_tools_are_advertised_to_the_provider() {
    let h = harness(vec![finished("hi")], MemoryFileSystem::new());
    block_on(h.agent.run(vec![Message::user("hi")], &h.context, |_| {})).expect("turn succeeds");

    let advertised: Vec<String> = h.provider.requests()[0]
        .tools
        .iter()
        .map(|spec| spec.name.to_string())
        .collect();
    assert_eq!(
        advertised,
        vec!["list_files", "read_file", "write_file"],
        "advertised in a stable order so the prompt prefix stays cacheable"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_provider_executed_call_replays_its_result_instead_of_running() {
    let files = MemoryFileSystem::new().with_file("/work/a.txt", "file body");
    let upstream = ToolCall::provider_executed(
        ToolCallId::new("c1").expect("id"),
        // A name the registry does not know: dispatching this would answer with an
        // unknown-tool error, so the assertion below proves nothing ran.
        ToolName::new("web_search").expect("tool"),
        serde_json::json!({"query": "trogonai"}).to_string(),
        "upstream answer".into(),
    );
    let h = harness(
        vec![
            calling(vec![
                upstream,
                call("c2", "read_file", serde_json::json!({"path": "a.txt"})),
            ]),
            finished("done"),
        ],
        files,
    );

    let mut started: Vec<String> = Vec::new();
    let report = block_on(h.agent.run(vec![Message::user("search")], &h.context, |event| {
        if let AgentEvent::ToolStarted { name } = event {
            started.push(name.to_string());
        }
    }))
    .expect("turn succeeds");

    assert_eq!(
        started,
        vec!["read_file"],
        "only trogonai's own call is dispatched; the provider's already ran"
    );

    let results: Vec<(String, ToolStatus)> = report
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, status, .. } => Some((content.clone(), *status)),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        vec![
            ("upstream answer".to_string(), ToolStatus::Success),
            (
                "<path>a.txt</path>\n<content>\n1: file body\n</content>".to_string(),
                ToolStatus::Success
            ),
        ],
        "every call is answered, in provider order, or the next request is invalid"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_turn_of_only_provider_executed_calls_ends_the_loop() {
    let h = harness(
        vec![calling(vec![ToolCall::provider_executed(
            ToolCallId::new("c1").expect("id"),
            ToolName::new("web_search").expect("tool"),
            "{}".into(),
            "upstream answer".into(),
        )])],
        MemoryFileSystem::new(),
    );

    // The script holds one turn. Asking for a second would exhaust it and fail,
    // so succeeding is the assertion that the loop stopped.
    let report = block_on(h.agent.run(vec![Message::user("search")], &h.context, |_| {}))
        .expect("the loop settles without another request");
    assert_eq!(report.turns, 1);
}

#[test]
fn empty_tool_failure_reaches_the_next_provider_request_with_meaningful_text() {
    struct EmptyFailure(ToolSpec);
    #[async_trait(?Send)]
    impl trogonai_harness_contracts::Tool for EmptyFailure {
        fn spec(&self) -> &ToolSpec {
            &self.0
        }
        async fn call(
            &self,
            _arguments: serde_json::Value,
            _context: &ToolContext,
        ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
            Ok(trogonai_harness_contracts::ToolOutcome::text("\n").as_error())
        }
    }
    let provider = Arc::new(ScriptedProvider::new(vec![
        calling(vec![call("empty", "broken", serde_json::json!({}))]),
        finished("recovered"),
    ]));
    let mut registry = Registry::new();
    registry
        .register(Arc::new(EmptyFailure(ToolSpec {
            name: ToolName::new("broken").unwrap(),
            description: "Fixture".into(),
            input_schema: serde_json::json!({"type":"object"}),
            risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
            permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
            permission_category: None,
        })))
        .unwrap();
    let agent = Agent::new(
        provider.clone(),
        Rc::new(Dispatcher::new(registry, Arc::new(AllowAll))),
        model(),
    );
    let context = ToolContext {
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("session").unwrap(),
        call_id: ToolCallId::new("empty").unwrap(),
        mode: trogonai_harness_contracts::PermissionMode::Auto,
        workspace_roots: Vec::new(),
        home: None,
        tool_result_store: None,
        cancel: trogonai_harness_host::CancelToken::new(),
        trace_parent: None,
    };
    let report = block_on(agent.run(vec![Message::user("use broken")], &context, |_| {})).unwrap();
    assert_eq!(report.turns, 2);
    let requests = provider.requests();
    assert!(requests[1].messages.iter().any(|message| matches!(message, Message::ToolResult { tool_call_id, content, status: ToolStatus::Error, .. } if tool_call_id.as_str() == "empty" && content == "Tool broken failed without a message.")));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn the_public_agent_retains_the_inferred_action_even_when_shell_is_unavailable() {
    let original = call("shell-run", "shell", serde_json::json!({"command":"true"}));
    let provider = Arc::new(ScriptedProvider::new(vec![
        calling(vec![original.clone()]),
        finished("done"),
    ]));
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the shell retains its native terminal owner seam"
    )]
    let shell = Arc::new(trogonai_harness_tools::shell::ShellTool::new());
    let registry = Registry::new().with(shell).unwrap();
    let agent = Agent::new(
        provider.clone(),
        Rc::new(Dispatcher::new(registry, Arc::new(AllowAll))),
        model(),
    );
    let context = harness(vec![], MemoryFileSystem::new()).context;
    let report = block_on(agent.run(vec![Message::user("run true")], &context, |_| {})).unwrap();
    let stored: Vec<_> = report.messages.iter().flat_map(Message::tool_calls).collect();
    assert_eq!(stored.len(), 1);
    let canonical: serde_json::Value = serde_json::from_str(&stored[0].arguments_json).unwrap();
    assert_eq!(canonical, serde_json::json!({"action":"run","command":"true"}));
    let requests = provider.requests();
    assert_eq!(
        requests[1]
            .messages
            .iter()
            .flat_map(Message::tool_calls)
            .collect::<Vec<_>>(),
        stored
    );
    assert_eq!(
        original.arguments_json,
        serde_json::json!({"command":"true"}).to_string()
    );
}
