use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::SystemTime;

use async_trait::async_trait;
use futures_executor::block_on;
use std::rc::Rc;
use trogonai_harness_contracts::{EventStream, NetworkFailure, NetworkFailureCause, ProviderRequest};
use trogonai_harness_gateway::NetworkCallKind;
use trogonai_harness_gateway::capabilities::GatewayMetadata;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_text::Capped;
use trogonai_harness_types::{FinishReason, ModelId, ToolCall, ToolCallId, ToolName};

use super::*;
use crate::observation::{Event, Observer};
use trogonai_harness_mcp::runtime::SelectedTool;
use trogonai_harness_types::chat::ToolStatus;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::tool_image::ToolImage;

struct Answering(Mutex<Option<Result<ProviderCompletion, ProviderError>>>);

impl Answering {
    fn with(answer: Result<ProviderCompletion, ProviderError>) -> Self {
        Self(Mutex::new(Some(answer)))
    }
}

#[async_trait]
impl StreamProvider for Answering {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let answer = self
            .0
            .lock()
            .expect("the answer is only taken once")
            .take()
            .ok_or_else(|| ProviderError::Malformed("asked twice".into()))?;
        let completion = answer?;
        let mut events: Vec<Result<StreamEvent, ProviderError>> = Vec::new();
        if let Some(content) = &completion.content {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn clock() -> Arc<FixedClock> {
    let clock = Arc::new(FixedClock::new());
    clock.advance(Duration::from_millis(1_700_000_000_000));
    clock
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
        messages: Vec::new(),
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: trogonai_harness_contracts::ToolChoice::Auto,
        options: trogonai_harness_contracts::RequestOptions::default(),
        images: trogonai_harness_contracts::VerifiedImages::none(),
    }
}

fn attempt<'a>(clock: &'a Arc<FixedClock>, cancel: &'a CancelToken) -> GatewayStep<'a> {
    GatewayStep {
        clock: clock.as_ref(),
        model: "anthropic/claude-opus-5",
        origin: CallOrigin::default(),
        cancel,
        interrupt: None,
        purpose: ModelPurpose::Agent,
        observation: None,
        telemetry: None,
        network: None,
        attempt: NonZeroU32::MIN,
    }
}

#[derive(Default)]
struct Recorded(std::cell::RefCell<Vec<Event>>);

impl Observer for Recorded {
    fn emit(&self, _work: Option<&trogonai_harness_types::WorkId>, event: Event) {
        self.0.borrow_mut().push(event);
    }
}

fn terminal_events(recorded: &Recorded) -> Vec<ModelEnd> {
    recorded
        .0
        .borrow()
        .iter()
        .filter_map(|event| match event {
            Event::ModelEnd { end, .. } => Some(end.clone()),
            Event::ModelStart { .. } | Event::ToolResult { .. } => None,
        })
        .collect()
}

fn observed_attempt<'a>(
    clock: &'a Arc<FixedClock>,
    cancel: &'a CancelToken,
    observation: &'a Observation,
) -> GatewayStep<'a> {
    let mut step = attempt(clock, cancel);
    step.observation = Some(observation);
    step
}

#[test]
fn a_settled_call_ends_once_with_the_tool_calls_it_issued() {
    let clock = clock();
    let cancel = CancelToken::new();
    let recorded = Rc::new(Recorded::default());
    let observation = Observation::new(recorded.clone());
    let provider = Answering::with(Ok(ProviderCompletion {
        finish_reason: Some(FinishReason::ToolCalls),
        tool_calls: vec![ToolCall::local(
            ToolCallId::new("q-call").expect("valid id"),
            ToolName::new("read").expect("valid name"),
            "{}".to_owned(),
        )],
        ..ProviderCompletion::default()
    }));

    block_on(stream_gateway_completion(
        &provider,
        request(),
        observed_attempt(&clock, &cancel, &observation),
        &mut Watching(|_| {}),
    ))
    .expect("the call settles");

    let ends = terminal_events(&recorded);
    assert_eq!(ends.len(), 1);
    assert!(matches!(
        &ends[0],
        ModelEnd::Completed { tool_call_ids, .. } if tool_call_ids.len() == 1
    ));
}

#[test]
fn a_transport_failure_ends_the_call_once_as_failed() {
    let clock = clock();
    let cancel = CancelToken::new();
    let recorded = Rc::new(Recorded::default());
    let observation = Observation::new(recorded.clone());
    let provider = Answering::with(Err(ProviderError::Malformed("bad".to_owned())));

    let _ = block_on(stream_gateway_completion(
        &provider,
        request(),
        observed_attempt(&clock, &cancel, &observation),
        &mut Watching(|_| {}),
    ));

    assert_eq!(
        terminal_events(&recorded),
        vec![ModelEnd::Failed { reason: "malformed" }]
    );
}

#[test]
fn a_step_writes_its_call_down_once_whatever_asked_and_whichever_attempt_it_was() {
    let clock = clock();
    let cancel = CancelToken::new();
    let journal = crate::compaction_trace::SessionTraceJournal::new(crate::diagnostics::SessionDiagnostics::new());
    let provider = Answering::with(Err(ProviderError::Malformed("bad".to_owned())));
    let mut step = attempt(&clock, &cancel);
    step.purpose = ModelPurpose::Vision;
    step.network = Some(&*journal);
    step.attempt = NonZeroU32::MIN.saturating_add(1);

    let _ = block_on(stream_gateway_completion(
        &provider,
        request(),
        step,
        &mut Watching(|_| {}),
    ));

    let calls = journal.lock().network_calls().to_vec();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].purpose(), Some(ModelPurpose::Vision));
    assert_eq!(calls[0].attempt(), 2);
    assert!(calls[0].is_error(), "{calls:?}");
}

#[test]
fn a_call_whose_future_is_dropped_ends_once_as_cancelled() {
    let clock = clock();
    let cancel = CancelToken::new();
    let recorded = Rc::new(Recorded::default());
    let observation = Observation::new(recorded.clone());
    struct Parked;

    #[async_trait]
    impl StreamProvider for Parked {
        async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
            Ok(Box::pin(futures_util::stream::pending()))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }
    }

    let mut watching = Watching(|_| {});
    let mut call = Box::pin(stream_gateway_completion(
        &Parked,
        request(),
        observed_attempt(&clock, &cancel, &observation),
        &mut watching,
    ));
    let waker = futures_util::task::noop_waker();
    let _ = call.as_mut().poll(&mut std::task::Context::from_waker(&waker));
    drop(call);

    assert_eq!(recorded.0.borrow().len(), 2);
    assert_eq!(terminal_events(&recorded).len(), 1);
}

#[test]
fn a_turn_the_provider_finished_settles_at_two_hundred() {
    let clock = clock();
    let cancel = CancelToken::new();
    let provider = Answering::with(Ok(ProviderCompletion {
        content: Some("hello".into()),
        finish_reason: Some(FinishReason::Stop),
        ..ProviderCompletion::default()
    }));

    let mut seen = Vec::new();
    let settled = block_on(stream_gateway_completion(
        &provider,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|event| seen.push(event)),
    ))
    .expect("a provider that answered");

    assert_eq!(settled.status, HttpStatus::new(200));
    assert_eq!(settled.completion.content.as_deref(), Some("hello"));
    assert_eq!(seen, vec![StreamEvent::Content("hello".into())]);
}

#[test]
fn a_request_that_never_left_is_unbilled_and_has_no_status() {
    let clock = clock();
    let cancel = CancelToken::new();
    let provider = Answering::with(Err(ProviderError::Transport {
        message: "no route to host".into(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::TransportInterrupted,
            delivery: trogonai_harness_contracts::Delivery::DefinitelyUnsent,
        },
    }));

    let failure = block_on(stream_gateway_completion(
        &provider,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|_| {}),
    ))
    .expect_err("a request that never left");

    let AttemptFailureError::Provider { error, metric } = failure else {
        panic!("a request that never left is still an attempt the trace holds");
    };
    assert_eq!(Settlement::of(&error), Settlement::Unbilled);
    assert_eq!(metric.status(), Some(HttpStatus::new(0)));
}

#[test]
fn a_request_that_may_have_been_served_is_ambiguous() {
    let clock = clock();
    let cancel = CancelToken::new();
    let provider = Answering::with(Err(ProviderError::Transport {
        message: "connection reset by peer".into(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::TransportInterrupted,
            delivery: trogonai_harness_contracts::Delivery::PossiblySent,
        },
    }));

    let failure = block_on(stream_gateway_completion(
        &provider,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|_| {}),
    ))
    .expect_err("a request that may have been served");

    let AttemptFailureError::Provider { error, .. } = failure else {
        panic!("a request that may have been served is a provider attempt");
    };
    assert_eq!(Settlement::of(&error), Settlement::Ambiguous);
}

#[test]
fn a_refusal_the_gateway_answered_with_settles_as_a_status_rather_than_a_fault() {
    let clock = clock();
    let cancel = CancelToken::new();
    let provider = Answering::with(Err(ProviderError::RateLimited {
        retry_after: Some(Duration::from_secs(30)),
    }));

    let failure = block_on(stream_gateway_completion(
        &provider,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|_| {}),
    ))
    .expect_err("a gateway that said no");

    let AttemptFailureError::Provider { metric, .. } = failure else {
        panic!("a refusal is still an attempt the trace holds");
    };
    assert_eq!(metric.status(), Some(HttpStatus::new(429)));
}

#[test]
fn cancelling_first_records_nothing() {
    let clock = clock();
    let cancel = CancelToken::new();
    cancel.cancel();
    let provider = Answering::with(Ok(ProviderCompletion::default()));

    let failure = block_on(stream_gateway_completion(
        &provider,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|_| {}),
    ))
    .expect_err("a caller that had already stopped");

    assert!(matches!(failure, AttemptFailureError::Cancelled));
}

#[test]
fn cancellation_wakes_a_provider_request_that_has_not_returned_a_stream() {
    struct PendingStart(Mutex<Option<futures_channel::oneshot::Sender<()>>>);

    #[async_trait]
    impl StreamProvider for PendingStart {
        async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
            if let Some(started) = self.0.lock().expect("start signal").take() {
                let _ = started.send(());
            }
            std::future::pending().await
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }
    }

    let (started, wait_started) = futures_channel::oneshot::channel();
    let provider = PendingStart(Mutex::new(Some(started)));
    let clock = clock();
    let cancel = CancelToken::new();
    let cancel_after_start = cancel.clone();
    let mut observer = Watching(|_| {});

    let (failure, ()) = block_on(futures_util::future::join(
        stream_gateway_completion(&provider, request(), attempt(&clock, &cancel), &mut observer),
        async move {
            wait_started.await.expect("provider start");
            cancel_after_start.cancel();
        },
    ));

    let AttemptFailureError::Provider { error, .. } = failure.expect_err("the parked provider request is cancelled")
    else {
        panic!("a started request settles as a provider attempt");
    };
    assert!(matches!(error, ProviderError::Cancelled));
}

#[test]
fn cancellation_wakes_a_provider_stream_waiting_for_its_next_event() {
    struct ParkedStream;

    #[async_trait]
    impl StreamProvider for ParkedStream {
        async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
            Ok(Box::pin(
                futures_util::stream::once(async { Ok(StreamEvent::Content("arrived".to_owned())) })
                    .chain(futures_util::stream::pending()),
            ))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }
    }

    let (observed, wait_observed) = futures_channel::oneshot::channel();
    let mut observed = Some(observed);
    let clock = clock();
    let cancel = CancelToken::new();
    let cancel_after_event = cancel.clone();
    let mut observer = Watching(move |_| {
        if let Some(observed) = observed.take() {
            let _ = observed.send(());
        }
    });

    let (failure, ()) = block_on(futures_util::future::join(
        stream_gateway_completion(&ParkedStream, request(), attempt(&clock, &cancel), &mut observer),
        async move {
            wait_observed.await.expect("first provider event");
            cancel_after_event.cancel();
        },
    ));

    let AttemptFailureError::Provider { error, .. } = failure.expect_err("the parked provider stream is cancelled")
    else {
        panic!("a started stream settles as a provider attempt");
    };
    assert!(matches!(error, ProviderError::Cancelled));
}

#[test]
fn an_interrupt_stops_one_streaming_call_without_cancelling_the_caller() {
    struct ParkedStream;

    #[async_trait]
    impl StreamProvider for ParkedStream {
        async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
            Ok(Box::pin(
                futures_util::stream::once(async { Ok(StreamEvent::Content("arrived".to_owned())) })
                    .chain(futures_util::stream::pending()),
            ))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }
    }

    let (observed, wait_observed) = futures_channel::oneshot::channel();
    let mut observed = Some(observed);
    let clock = clock();
    let cancel = CancelToken::new();
    let interrupt = CancelToken::new();
    let interrupt_after_event = interrupt.clone();
    let mut observer = Watching(move |_| {
        if let Some(observed) = observed.take() {
            let _ = observed.send(());
        }
    });
    let mut step = attempt(&clock, &cancel);
    step.interrupt = Some(&interrupt);

    let (failure, ()) = block_on(futures_util::future::join(
        stream_gateway_completion(&ParkedStream, request(), step, &mut observer),
        async move {
            wait_observed.await.expect("first provider event");
            interrupt_after_event.cancel();
        },
    ));

    let AttemptFailureError::Provider { error, .. } = failure.expect_err("the parked provider stream is interrupted")
    else {
        panic!("a started stream settles as a provider attempt");
    };
    assert!(matches!(error, ProviderError::Cancelled));
    assert!(!cancel.is_cancelled());
}

#[test]
fn a_stream_that_stops_before_it_finishes_is_not_an_empty_turn() {
    struct Truncating;

    #[async_trait]
    impl StreamProvider for Truncating {
        async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
            Ok(Box::pin(futures_util::stream::iter(vec![Ok(StreamEvent::Content(
                "half an answ".into(),
            ))])))
        }

        async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
            Ok(Vec::new())
        }
    }

    let clock = clock();
    let cancel = CancelToken::new();

    let failure = block_on(stream_gateway_completion(
        &Truncating,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|_| {}),
    ))
    .expect_err("a stream that never said it finished");

    let AttemptFailureError::Provider { error, .. } = failure else {
        panic!("a truncated stream is a provider failure");
    };
    assert!(matches!(error, ProviderError::Malformed(_)));
}

#[test]
fn a_turn_that_stopped_without_saying_why_is_recorded_as_such() {
    let clock = clock();
    let cancel = CancelToken::new();
    let provider = Answering::with(Ok(ProviderCompletion::default()));

    let settled = block_on(stream_gateway_completion(
        &provider,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|_| {}),
    ))
    .expect("a provider that answered");

    assert_eq!(
        settled.metric.stop_reason().map(Capped::text),
        Some(MISSING_PROVIDER_FINISH)
    );
}

#[test]
fn the_bytes_a_turn_sent_back_count_its_text_and_its_calls() {
    let completion = ProviderCompletion {
        content: Some("abcd".into()),
        tool_calls: vec![ToolCall::local(
            ToolCallId::new("r-call").expect("a well-formed call id"),
            ToolName::new("read").expect("a well-formed tool name"),
            "{}".into(),
        )],
        ..ProviderCompletion::default()
    };

    assert_eq!(response_bytes(&completion), 4 + 6 + 4 + 2);
}

#[test]
fn a_prompt_refused_for_its_size_says_which_model_refused_it_and_what_it_holds() {
    let known = Capabilities::resolve(
        "provider/large-model",
        Some(&GatewayMetadata {
            context_window: std::num::NonZeroU32::new(1_000_000),
            max_output_tokens: std::num::NonZeroU32::new(128_000),
            ..GatewayMetadata::default()
        }),
    );

    let detail = payload_refusal_detail(PAYLOAD_TOO_LARGE, "provider detail", "provider/large-model", &known);

    assert!(detail.contains("provider detail"));
    assert!(detail.contains("model=provider/large-model"));
    assert!(detail.contains("context_window_tokens=1000000"));
    assert!(detail.contains("max_output_tokens=128000"));
    assert!(!detail.contains("input_tokens="));
}

#[test]
fn a_limit_nobody_published_is_left_out_rather_than_guessed_at() {
    let unknown = Capabilities::for_model("provider/private-model");
    let detail = payload_refusal_detail(PAYLOAD_TOO_LARGE, "", "provider/private-model", &unknown);

    assert!(detail.contains("model=provider/private-model"));
    assert!(!detail.contains("context_window_tokens="));
    assert!(!detail.contains("max_output_tokens="));
    assert!(!detail.starts_with('\n'));
}

#[test]
fn any_status_but_the_size_refusal_is_left_exactly_as_it_arrived() {
    let capabilities = Capabilities::for_model("provider/private-model");
    let detail = payload_refusal_detail(
        HttpStatus::new(500),
        "upstream fell over",
        "provider/private-model",
        &capabilities,
    );

    assert!(matches!(detail, Cow::Borrowed("upstream fell over")));
}

#[test]
fn snapshot_dynamic_tools_refreshes_stale_bindings_and_omits_unavailable_ones() {
    fn binding(catalog_generation: u64) -> McpToolBinding {
        McpToolBinding {
            runtime_generation: 1,
            connection_generation: 1,
            catalog_generation,
            auth_generation: 1,
            authority_id: 1,
            definition_digest: trogonai_harness_types::ContentHash::of(b"mcp_stale"),
        }
    }

    struct Snapshots;
    #[async_trait::async_trait]
    impl McpDefinitionSnapshot for Snapshots {
        async fn snapshot_mcp_definition(&self, name: &str, _known: McpToolBinding) -> DefinitionSnapshot {
            match name {
                "mcp_stale" => DefinitionSnapshot::Updated(SelectedTool {
                    name: "mcp_stale".to_owned(),
                    schema_json: r#"{"name":"mcp_stale","description":"Fresh","inputSchema":{"type":"object"}}"#
                        .to_owned(),
                    mcp_binding: Some(binding(2)),
                }),
                "mcp_gone" => DefinitionSnapshot::Unavailable,
                _ => DefinitionSnapshot::Current,
            }
        }
    }

    let binding = binding(1);
    let stale_schema = r#"{"name":"mcp_stale","description":"Stale","inputSchema":{"type":"object"}}"#;
    let current_schema = r#"{"name":"mcp_current","description":"Current","inputSchema":{"type":"object"}}"#;
    let mut selected = SelectedDynamicTools::new();
    let gone_schema = r#"{"name":"mcp_gone","description":"Gone","inputSchema":{"type":"object"}}"#;
    for (name, schema) in [
        ("mcp_stale", stale_schema),
        ("mcp_gone", gone_schema),
        ("mcp_current", current_schema),
    ] {
        record_selected_dynamic_tool(
            &mut selected,
            &SelectedDynamicTool {
                name: name.to_owned(),
                schema_json: schema.to_owned(),
                mcp_binding: Some(binding),
            },
        )
        .expect("each seeded schema is valid");
    }

    let offered =
        futures_executor::block_on(snapshot_dynamic_tools(Some(&Snapshots), &mut selected)).expect("refresh succeeds");

    assert_eq!(offered.len(), 2);
    assert!(offered.iter().any(|tool| tool.name == "mcp_stale"));
    assert!(offered.iter().any(|tool| tool.name == "mcp_current"));
    assert!(offered.iter().all(|tool| tool.name != "mcp_gone"));
    assert!(selected.as_slice()[0].schema_json.contains("Fresh"));
}

#[test]
fn selected_mcp_schemas_replace_old_definitions_without_duplicate_names() {
    let lookup_schema = r#"{"name":"mcp_fixture_lookup","description":"Lookup","inputSchema":{"type":"object","properties":{"old_value":{"type":"string"}}}}"#;
    let other_schema = r#"{"name":"mcp_fixture_other","description":"Other","inputSchema":{"type":"object"}}"#;
    let updated_schema = r#"{"name":"mcp_fixture_lookup","description":"Updated lookup","inputSchema":{"type":"object","properties":{"new_value":{"type":"string"}}}}"#;

    let mut tools = SelectedDynamicTools::new();
    tools
        .record_selected_dynamic_tools(&ToolExecutionResult {
            selected_dynamic_tool: Some(SelectedDynamicTool {
                name: "mcp_fixture_lookup".to_owned(),
                schema_json: lookup_schema.to_owned(),
                mcp_binding: None,
            }),
            ..ToolExecutionResult::success("selected")
        })
        .expect("the first schema is valid");
    tools
        .record_selected_dynamic_tools(&ToolExecutionResult {
            selected_dynamic_tool: Some(SelectedDynamicTool {
                name: "mcp_fixture_other".to_owned(),
                schema_json: other_schema.to_owned(),
                mcp_binding: None,
            }),
            ..ToolExecutionResult::success("selected")
        })
        .expect("the second schema is valid");
    tools
        .record_selected_dynamic_tools(&ToolExecutionResult {
            selected_dynamic_tool: Some(SelectedDynamicTool {
                name: "mcp_fixture_lookup".to_owned(),
                schema_json: updated_schema.to_owned(),
                mcp_binding: None,
            }),
            ..ToolExecutionResult::success("selected")
        })
        .expect("the updated schema is valid");

    assert_eq!(tools.len(), 2);
    assert_eq!(tools.as_slice()[0].schema_json, updated_schema);
}

#[test]
fn tool_images_are_stripped_when_the_provider_cannot_take_bytes() {
    let messages = vec![Message::ToolResult {
        tool_call_id: ToolCallId::new("r-call").expect("a static call id"),
        tool_name: ToolName::new("vision").expect("a static tool name"),
        content: "screenshot bytes".to_owned(),
        created_at: None,
        status: ToolStatus::Success,
        memory: Some(ToolResultMemory::inline(18, 18, false).carrying(vec![ToolImage {
            data: "aGk=".to_owned(),
            mime_type: "image/png".to_owned(),
        }])),
    }];

    let projected = project_tool_image_messages(&messages, false, 256);
    let Message::ToolResult { content, memory, .. } = &projected[0] else {
        panic!("the tool result stays a tool result");
    };

    assert!(content.starts_with(TOOL_IMAGES_NOT_SENT_NOTICE));
    assert!(content.contains("screenshot bytes"));
    assert!(memory.as_ref().expect("memory remains").images().is_empty());
}

#[test]
fn the_same_dynamic_tool_resolving_twice_is_advertised_once() {
    fn resolved(name: &str) -> ToolExecutionResult {
        ToolExecutionResult {
            selected_dynamic_tool: Some(SelectedDynamicTool {
                name: name.to_owned(),
                schema_json: format!("{{\"title\":\"{name}\"}}"),
                mcp_binding: None,
            }),
            ..ToolExecutionResult::success(String::new())
        }
    }

    let mut selected = SelectedDynamicTools::new();
    assert!(selected.is_empty());

    selected.record(&resolved("search"));
    selected.record(&resolved("search"));
    selected.record(&resolved("fetch"));
    selected.record(&ToolExecutionResult::success(String::new()));

    assert_eq!(selected.len(), 2);
    assert_eq!(selected.as_slice()[0].name, "search");
    assert_eq!(selected.as_slice()[1].name, "fetch");
    assert_eq!(selected.as_slice()[0].schema_json, "{\"title\":\"search\"}");
}

fn an_offered_tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("a static tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        risk: trogonai_harness_contracts::tool::ToolRisk::ReadOnly,
        permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
        permission_category: None,
    }
}

fn a_resolved_dynamic_tool() -> SelectedDynamicTools {
    let mut selected = SelectedDynamicTools::new();
    selected.record(&ToolExecutionResult {
        selected_dynamic_tool: Some(SelectedDynamicTool {
            name: "search".to_owned(),
            schema_json: r#"{"name":"search","description":"Search.","inputSchema":{"type":"object"}}"#.to_owned(),
            mcp_binding: None,
        }),
        ..ToolExecutionResult::success(String::new())
    });
    selected
}

fn an_exposure(
    first_call: &FirstCallToolChoice,
    forbids_tool_calls: bool,
    recovery: Option<Strategy>,
    vision: VisionMode,
) -> StepToolExposure {
    StepToolExposure::decide(
        vec![an_offered_tool("read_file")],
        &a_resolved_dynamic_tool(),
        ToolExposureInput {
            forbids_tool_calls,
            recovery,
            first_call,
            vision,
        },
    )
}

#[test]
fn a_step_that_may_still_call_tools_is_shown_all_of_them() {
    let first_call = FirstCallToolChoice::configured(ToolChoice::Auto);
    let exposure = an_exposure(&first_call, false, None, VisionMode::Optional);

    assert_eq!(exposure.tools().len(), 1);
    assert_eq!(exposure.choice(), &ToolChoice::Auto);

    let dynamic = exposure.dynamic();
    assert_eq!(dynamic.len(), 1);
    assert_eq!(dynamic[0].name.as_str(), "search");
    assert_eq!(dynamic[0].description, "Search.");
    assert_eq!(dynamic[0].input_schema, serde_json::json!({"type":"object"}));
}

/// A schema without the members a declaration is written from is one no
/// provider could be shown, which is why
/// [`record_selected_dynamic_tool`] refuses it on the validating path.
#[test]
fn a_selection_whose_schema_names_no_tool_is_not_advertised() {
    let mut selected = SelectedDynamicTools::new();
    selected.record(&ToolExecutionResult {
        selected_dynamic_tool: Some(SelectedDynamicTool {
            name: "search".to_owned(),
            schema_json: "{}".to_owned(),
            mcp_binding: None,
        }),
        ..ToolExecutionResult::success(String::new())
    });
    let first_call = FirstCallToolChoice::configured(ToolChoice::Auto);

    let exposure = StepToolExposure::decide(
        Vec::new(),
        &selected,
        ToolExposureInput {
            forbids_tool_calls: false,
            recovery: None,
            first_call: &first_call,
            vision: VisionMode::Optional,
        },
    );

    assert!(exposure.dynamic().is_empty());
}

#[test]
fn a_last_word_may_call_nothing_but_still_shows_the_tools_the_cached_prompt_began_with() {
    let first_call = FirstCallToolChoice::configured(ToolChoice::Auto);
    let exposure = an_exposure(&first_call, true, None, VisionMode::Optional);

    assert_eq!(exposure.choice(), &ToolChoice::None);
    assert_eq!(exposure.tools().len(), 1);
    assert_eq!(exposure.dynamic().len(), 1);
}

#[test]
fn a_step_finding_out_what_a_tool_did_is_not_asked_for_another_call() {
    let first_call = FirstCallToolChoice::configured(ToolChoice::Auto);
    let exposure = an_exposure(&first_call, false, Some(Strategy::ReconcileTool), VisionMode::Optional);

    assert_eq!(exposure.choice(), &ToolChoice::None);
    assert_eq!(exposure.tools().len(), 1);
}

#[test]
fn the_first_call_of_a_turn_carries_what_the_configuration_asked_for() {
    let first_call = FirstCallToolChoice::configured(ToolChoice::None);
    let exposure = an_exposure(&first_call, false, None, VisionMode::Optional);

    assert_eq!(exposure.choice(), &ToolChoice::None);
}

#[test]
fn a_turn_carries_the_configured_choice_once_and_then_leaves_it_to_the_model() {
    let mut first_call = FirstCallToolChoice::configured(ToolChoice::None);
    assert_eq!(first_call.applying_to(VisionMode::Optional), Some(ToolChoice::None),);

    first_call.spent_by(VisionMode::Optional);

    assert_eq!(first_call.applying_to(VisionMode::Optional), None);
    assert_eq!(
        an_exposure(&first_call, false, None, VisionMode::Optional).choice(),
        &ToolChoice::Auto,
    );
}

#[test]
fn a_request_the_model_must_answer_by_looking_neither_carries_nor_spends_it() {
    let mut first_call = FirstCallToolChoice::configured(ToolChoice::None);

    assert_eq!(first_call.applying_to(VisionMode::Required), None);
    assert_eq!(
        an_exposure(&first_call, false, None, VisionMode::Required).choice(),
        &ToolChoice::Auto,
    );

    first_call.spent_by(VisionMode::Required);

    assert_eq!(first_call.applying_to(VisionMode::Optional), Some(ToolChoice::None),);
}

fn a_provider_failure(error: ProviderError) -> AttemptFailureError {
    AttemptFailureError::Provider {
        error,
        metric: Box::new(TracedNetworkCall::new(
            NetworkCallKind::Gateway,
            SystemTime::UNIX_EPOCH,
            Duration::from_millis(1),
        )),
    }
}

fn a_transport_failure(cause: NetworkFailureCause, delivery: Delivery) -> AttemptFailureError {
    a_provider_failure(ProviderError::Transport {
        message: "the connection went".to_owned(),
        failure: NetworkFailure { cause, delivery },
    })
}

#[test]
fn an_attempt_the_provider_was_actually_asked_counts_against_the_budget() {
    let account = FailedAttemptAccount::of(
        &a_provider_failure(ProviderError::Malformed("half a turn".to_owned())),
        2,
        FailureCause::TransportInterrupted,
    );

    assert_eq!(account.consumed_attempts(), 3);
}

#[test]
fn a_turn_stopped_before_its_request_left_is_charged_for_nothing() {
    let account = FailedAttemptAccount::of(&AttemptFailureError::Cancelled, 2, FailureCause::TransportInterrupted);

    assert_eq!(account.consumed_attempts(), 2);
    assert_eq!(account.diagnostic().as_str(), "cancelled");
    assert_eq!(account.delivery(), Delivery::DefinitelyUnsent);
}

#[test]
fn a_transport_that_said_what_happened_is_blamed_for_it() {
    let account = FailedAttemptAccount::of(
        &a_transport_failure(NetworkFailureCause::SystemResumed, Delivery::PossiblySent),
        0,
        FailureCause::ProviderUnavailable,
    );

    assert_eq!(account.cause(), FailureCause::SystemResumed);
    assert_eq!(account.delivery(), Delivery::PossiblySent);
    assert_eq!(account.diagnostic().as_str(), "transport");
}

#[test]
fn a_failure_the_transport_said_nothing_about_keeps_what_the_turn_was_recovering_from() {
    let account = FailedAttemptAccount::of(
        &a_provider_failure(ProviderError::Upstream {
            status: 503,
            message: "away".to_owned(),
        }),
        1,
        FailureCause::RateLimited,
    );

    assert_eq!(account.cause(), FailureCause::RateLimited);
    assert_eq!(account.delivery(), Delivery::DefinitelyUnsent);
}

#[test]
fn a_request_that_may_already_have_been_served_says_so() {
    let account = FailedAttemptAccount::of(
        &a_transport_failure(NetworkFailureCause::TransportInterrupted, Delivery::DefinitelyUnsent),
        0,
        FailureCause::ProviderUnavailable,
    );

    assert_eq!(account.delivery(), Delivery::DefinitelyUnsent);
    assert_eq!(account.cause(), FailureCause::TransportInterrupted);
}

fn a_recovery_of(failure: &AttemptFailureError, input: AttemptRecoveryInput) -> AttemptRecovery {
    AttemptRecovery::of(
        &FailedAttemptAccount::of(failure, 0, FailureCause::ProviderUnavailable),
        input,
    )
}

fn a_failed_attempt() -> AttemptRecoveryInput {
    AttemptRecoveryInput {
        progress: StreamProgress::default(),
        attempts: AttemptState::new(1).with_limit(5),
        pacing: RetryPacing::Idle,
        tool: ToolEvidence::None,
        recovering: None,
        cancelled: false,
        exchange_progress: Progress::Unknown,
        recovery_elapsed: None,
    }
}

#[test]
fn a_failure_the_transport_diagnosed_is_put_to_the_policy() {
    let recovery = a_recovery_of(
        &a_transport_failure(NetworkFailureCause::TransportInterrupted, Delivery::DefinitelyUnsent),
        a_failed_attempt(),
    );

    assert_eq!(recovery.decision().strategy, Strategy::RetryRequest);
    assert!(recovery.will_auto_retry());
    assert!(recovery.replay_safe());
}

#[test]
fn a_failure_the_transport_said_nothing_about_stops_the_turn() {
    let recovery = a_recovery_of(
        &a_provider_failure(ProviderError::Malformed("half a turn".to_owned())),
        a_failed_attempt(),
    );

    assert_eq!(recovery.decision(), Decision::stopping());
    assert!(!recovery.will_auto_retry());
    assert!(!recovery.replay_safe());
}

#[test]
fn an_answer_that_had_already_started_arriving_is_not_replayed() {
    let recovery = a_recovery_of(
        &a_transport_failure(NetworkFailureCause::TransportInterrupted, Delivery::DefinitelyUnsent),
        AttemptRecoveryInput {
            progress: StreamProgress {
                text_bytes: 12,
                ..StreamProgress::default()
            },
            ..a_failed_attempt()
        },
    );

    assert!(!recovery.replay_safe());
}

#[test]
fn a_reconciliation_that_started_another_tool_stops_for_a_person_to_look() {
    let recovery = a_recovery_of(
        &a_transport_failure(NetworkFailureCause::TransportInterrupted, Delivery::DefinitelyUnsent),
        AttemptRecoveryInput {
            progress: StreamProgress {
                saw_tool_start: true,
                ..StreamProgress::default()
            },
            recovering: Some(Strategy::ReconcileTool),
            ..a_failed_attempt()
        },
    );

    assert_eq!(recovery.decision(), Decision::inspect_uncertain_tool());
    assert!(!recovery.will_auto_retry());
}

#[test]
fn a_reconciliation_that_started_no_tool_is_decided_like_any_other_failure() {
    let recovery = a_recovery_of(
        &a_transport_failure(NetworkFailureCause::TransportInterrupted, Delivery::DefinitelyUnsent),
        AttemptRecoveryInput {
            recovering: Some(Strategy::ReconcileTool),
            ..a_failed_attempt()
        },
    );

    assert_eq!(recovery.decision().strategy, Strategy::RetryRequest);
}

#[test]
fn a_turn_the_person_stopped_is_not_retried_however_it_failed() {
    let recovery = a_recovery_of(
        &a_transport_failure(NetworkFailureCause::TransportInterrupted, Delivery::DefinitelyUnsent),
        AttemptRecoveryInput {
            cancelled: true,
            ..a_failed_attempt()
        },
    );

    assert_eq!(recovery.decision().strategy, Strategy::Stop);
    assert!(!recovery.will_auto_retry());
}

fn a_started_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a printable call id"),
        ToolName::new("read_file").expect("a well-formed tool name"),
        "{}".to_owned(),
    )
}

fn an_answer_of(finish: Option<FinishReason>, calls: Vec<ToolCall>) -> ProviderCompletion {
    ProviderCompletion {
        content: Some("here is what happened".into()),
        tool_calls: calls,
        finish_reason: finish,
        ..ProviderCompletion::default()
    }
}

fn an_answered_input(recovery: Option<Strategy>, progress: StreamProgress) -> AnsweredAttemptInput {
    AnsweredAttemptInput {
        progress,
        recovery,
        preserved_tool_evidence: ToolEvidence::None,
    }
}

#[test]
fn a_reconciliation_answered_with_another_call_is_not_used() {
    let answer = an_answer_of(Some(FinishReason::ToolCalls), vec![a_started_call()]);

    assert_eq!(
        AnsweredAttempt::of(
            &answer,
            an_answered_input(Some(Strategy::ReconcileTool), StreamProgress::default()),
        ),
        AnsweredAttempt::UnexpectedToolCall,
    );
}

#[test]
fn a_reconciliation_that_only_started_a_tool_is_not_used_either() {
    let answer = an_answer_of(Some(FinishReason::Stop), Vec::new());
    let progress = StreamProgress {
        saw_tool_start: true,
        ..StreamProgress::default()
    };

    assert_eq!(
        AnsweredAttempt::of(&answer, an_answered_input(Some(Strategy::ReconcileTool), progress),),
        AnsweredAttempt::UnexpectedToolCall,
    );
}

#[test]
fn a_rejected_reconciliation_writes_down_that_nobody_knows() {
    let rejected = AnsweredAttempt::UnexpectedToolCall;

    assert_eq!(rejected.checkpoint_tool_evidence(), ToolEvidence::Uncertain);
    assert_eq!(
        rejected.diagnostic(),
        Some(ModelFailureDiagnostic::new("UnexpectedToolCallDuringReconciliation")),
    );
    assert!(!rejected.keeps_provider_tools());
}

#[test]
fn a_reconciliation_that_described_the_tool_is_used() {
    let answer = an_answer_of(Some(FinishReason::Stop), Vec::new());

    let settled = AnsweredAttempt::of(
        &answer,
        an_answered_input(Some(Strategy::ReconcileTool), StreamProgress::default()),
    );

    assert_eq!(
        settled,
        AnsweredAttempt::Usable {
            disposition: Disposition::Completed,
            tool_evidence: ToolEvidence::None,
        },
    );
    assert_eq!(settled.diagnostic(), None);
}

#[test]
fn an_answer_nothing_was_being_reconciled_by_may_call_a_tool() {
    let answer = an_answer_of(Some(FinishReason::ToolCalls), vec![a_started_call()]);

    assert_eq!(
        AnsweredAttempt::of(&answer, an_answered_input(None, StreamProgress::default())),
        AnsweredAttempt::Usable {
            disposition: Disposition::Completed,
            tool_evidence: ToolEvidence::Uncertain,
        },
    );
}

#[test]
fn an_answer_that_was_cut_off_keeps_the_calls_the_provider_already_ran() {
    let answer = an_answer_of(None, Vec::new());

    let settled = AnsweredAttempt::of(&answer, an_answered_input(None, StreamProgress::default()));

    assert_eq!(
        settled,
        AnsweredAttempt::Usable {
            disposition: Disposition::Interrupted,
            tool_evidence: ToolEvidence::None,
        },
    );
    assert!(settled.keeps_provider_tools());
}

#[test]
fn an_answer_the_provider_failed_keeps_them_too() {
    let answer = an_answer_of(Some(FinishReason::ProviderError), Vec::new());

    assert!(AnsweredAttempt::of(&answer, an_answered_input(None, StreamProgress::default())).keeps_provider_tools());
}

#[test]
fn an_answer_that_finished_leaves_its_calls_to_the_ordinary_path() {
    let answer = an_answer_of(Some(FinishReason::Stop), Vec::new());

    assert!(!AnsweredAttempt::of(&answer, an_answered_input(None, StreamProgress::default())).keeps_provider_tools());
}

#[test]
fn an_attempt_that_saw_nothing_keeps_what_an_earlier_one_established() {
    let answer = an_answer_of(Some(FinishReason::Stop), Vec::new());

    assert_eq!(
        AnsweredAttempt::of(
            &answer,
            AnsweredAttemptInput {
                progress: StreamProgress::default(),
                recovery: None,
                preserved_tool_evidence: ToolEvidence::Confirmed,
            },
        )
        .checkpoint_tool_evidence(),
        ToolEvidence::Confirmed,
    );
}

fn a_refusal_input(attempts: AttemptState) -> RefusedAttemptInput {
    RefusedAttemptInput {
        attempts,
        pacing: RetryPacing::Idle,
        progress: StreamProgress::default(),
        tool: ToolEvidence::None,
        cancelled: false,
    }
}

#[test]
fn a_gateway_that_asked_for_a_slower_rate_is_waited_out() {
    let refusal = RefusedAttempt::of(
        &ProviderError::RateLimited {
            retry_after: Some(Duration::from_secs(2)),
        },
        a_refusal_input(AttemptState { consumed: 1, limit: 5 }),
    )
    .expect("a status worth asking again after");

    assert_eq!(refusal.cause(), FailureCause::RateLimited);
    assert_eq!(refusal.diagnostic().as_str(), "HTTP 429");
    assert!(refusal.will_auto_retry());
    assert_eq!(refusal.decision().delay, Duration::from_secs(2));
}

#[test]
fn a_gateway_that_is_down_is_asked_again_and_says_what_it_said() {
    let refusal = RefusedAttempt::of(
        &ProviderError::Upstream {
            status: 503,
            message: "upstream is unavailable".to_owned(),
        },
        a_refusal_input(AttemptState { consumed: 1, limit: 5 }),
    )
    .expect("a status worth asking again after");

    assert_eq!(refusal.cause(), FailureCause::ProviderUnavailable);
    assert_eq!(refusal.diagnostic().as_str(), "HTTP 503: upstream is unavailable");
    assert!(refusal.will_auto_retry());
}

#[test]
fn a_status_that_asking_again_cannot_fix_is_not_recovered_from() {
    assert!(
        RefusedAttempt::of(
            &ProviderError::Upstream {
                status: 404,
                message: "no such model".to_owned(),
            },
            a_refusal_input(AttemptState { consumed: 1, limit: 5 }),
        )
        .is_none()
    );
}

#[test]
fn a_fault_that_never_got_a_status_is_not_a_refusal() {
    assert!(
        RefusedAttempt::of(
            &ProviderError::Transport {
                message: "connection reset".to_owned(),
                failure: NetworkFailure {
                    cause: NetworkFailureCause::TransportInterrupted,
                    delivery: Delivery::DefinitelyUnsent,
                },
            },
            a_refusal_input(AttemptState { consumed: 1, limit: 5 }),
        )
        .is_none()
    );
}

#[test]
fn a_turn_out_of_requests_still_retries_because_exhaustion_no_longer_terminates() {
    let refusal = RefusedAttempt::of(
        &ProviderError::RateLimited { retry_after: None },
        a_refusal_input(AttemptState { consumed: 5, limit: 5 }),
    )
    .expect("a status worth asking again after");

    assert!(refusal.will_auto_retry());
}

#[test]
fn a_turn_the_person_stopped_is_not_retried_after_a_refusal() {
    let refusal = RefusedAttempt::of(
        &ProviderError::RateLimited { retry_after: None },
        RefusedAttemptInput {
            cancelled: true,
            ..a_refusal_input(AttemptState { consumed: 1, limit: 5 })
        },
    )
    .expect("a status worth asking again after");

    assert!(!refusal.will_auto_retry());
}

fn an_unfinished_input(preserved: ToolEvidence) -> UnfinishedAnswerInput {
    UnfinishedAnswerInput {
        attempts: AttemptState { consumed: 1, limit: 5 },
        pacing: RetryPacing::Idle,
        progress: StreamProgress::default(),
        preserved_tool_evidence: preserved,
        cancelled: false,
    }
}

fn a_stopped_answer(finish: Option<FinishReason>, content: Option<&str>) -> ProviderCompletion {
    ProviderCompletion {
        content: content.map(Into::into),
        finish_reason: finish,
        ..ProviderCompletion::default()
    }
}

#[test]
fn an_answer_that_stopped_without_saying_why_is_a_response_interruption() {
    let unfinished = UnfinishedAnswer::of(
        &a_stopped_answer(None, Some("half an ans")),
        an_unfinished_input(ToolEvidence::None),
    )
    .expect("an answer that did not finish");

    assert_eq!(unfinished.cause(), FailureCause::ResponseInterrupted);
    assert_eq!(unfinished.diagnostic().as_str(), "StreamInterrupted");
    assert!(unfinished.showed_text());
    assert!(unfinished.will_auto_retry());
}

#[test]
fn an_answer_the_provider_failed_blames_the_provider() {
    let unfinished = UnfinishedAnswer::of(
        &a_stopped_answer(Some(FinishReason::ProviderError), None),
        an_unfinished_input(ToolEvidence::None),
    )
    .expect("an answer that did not finish");

    assert_eq!(unfinished.cause(), FailureCause::ProviderUnavailable);
    assert_eq!(unfinished.diagnostic().as_str(), "provider_error");
    assert!(!unfinished.showed_text());
}

#[test]
fn an_answer_the_provider_refused_to_write_says_which_of_the_two_it_was() {
    let unfinished = UnfinishedAnswer::of(
        &a_stopped_answer(Some(FinishReason::ContentFilter), None),
        an_unfinished_input(ToolEvidence::None),
    )
    .expect("an answer that did not finish");

    assert_eq!(unfinished.cause(), FailureCause::ContentFilter);
    assert_eq!(unfinished.diagnostic().as_str(), "content_filter");
}

#[test]
fn an_answer_that_ended_the_way_it_said_it_would_is_not_recovered_from() {
    assert!(
        UnfinishedAnswer::of(
            &a_stopped_answer(Some(FinishReason::Stop), Some("done")),
            an_unfinished_input(ToolEvidence::None),
        )
        .is_none()
    );
    assert!(
        UnfinishedAnswer::of(
            &a_stopped_answer(Some(FinishReason::Length), Some("cut off")),
            an_unfinished_input(ToolEvidence::None),
        )
        .is_none()
    );
}

#[test]
fn an_answer_that_showed_nothing_and_started_nothing_may_be_asked_for_again() {
    let unfinished = UnfinishedAnswer::of(
        &a_stopped_answer(Some(FinishReason::ProviderError), None),
        an_unfinished_input(ToolEvidence::None),
    )
    .expect("an answer that did not finish");

    assert!(unfinished.replay_safe());
}

#[test]
fn an_answer_a_person_already_saw_part_of_is_not_replayed() {
    let unfinished = UnfinishedAnswer::of(
        &a_stopped_answer(Some(FinishReason::ProviderError), Some("half an ans")),
        an_unfinished_input(ToolEvidence::None),
    )
    .expect("an answer that did not finish");

    assert!(!unfinished.replay_safe());
    assert!(unfinished.showed_text());
}

#[test]
fn an_answer_that_proved_nothing_keeps_what_an_earlier_attempt_proved() {
    let unfinished = UnfinishedAnswer::of(
        &a_stopped_answer(None, Some("half an ans")),
        an_unfinished_input(ToolEvidence::Confirmed),
    )
    .expect("an answer that did not finish");

    assert_eq!(unfinished.tool_evidence(), ToolEvidence::Confirmed);
}

#[test]
fn an_unfinished_answer_the_person_stopped_is_not_asked_for_again() {
    let unfinished = UnfinishedAnswer::of(
        &a_stopped_answer(None, Some("half an ans")),
        UnfinishedAnswerInput {
            cancelled: true,
            ..an_unfinished_input(ToolEvidence::None)
        },
    )
    .expect("an answer that did not finish");

    assert!(!unfinished.will_auto_retry());
}

#[test]
fn an_answer_that_never_finished_cannot_be_stepped_on() {
    let unusable = UnusableAnswer::of(&an_answer_of(None, Vec::new()), VisionMode::Optional)
        .expect("an answer that cannot be used");

    assert_eq!(unusable, UnusableAnswer::Interrupted);
    assert_eq!(
        unusable.diagnostic().expect("a name for the terminal status").as_str(),
        "StreamInterrupted"
    );
    assert_eq!(unusable.outcome(), PromptOutcome::StreamInterrupted);
}

#[test]
fn an_answer_the_provider_stopped_itself_is_named_by_the_provider() {
    let unusable = UnusableAnswer::of(
        &an_answer_of(Some(FinishReason::ContentFilter), Vec::new()),
        VisionMode::Optional,
    )
    .expect("an answer that cannot be used");

    assert_eq!(unusable, UnusableAnswer::ProviderFailed { content_filtered: true });
    assert!(unusable.diagnostic().is_none());
    assert_eq!(unusable.outcome(), PromptOutcome::ContentFilter);
}

#[test]
fn an_answer_the_provider_broke_on_is_told_apart_from_one_it_refused() {
    let unusable = UnusableAnswer::of(
        &an_answer_of(Some(FinishReason::ProviderError), Vec::new()),
        VisionMode::Optional,
    )
    .expect("an answer that cannot be used");

    assert_eq!(
        unusable,
        UnusableAnswer::ProviderFailed {
            content_filtered: false
        }
    );
    assert_eq!(unusable.outcome(), PromptOutcome::ProviderError);
}

#[test]
fn an_answer_that_said_it_was_calling_nothing_is_an_invalid_finish() {
    let unusable = UnusableAnswer::of(
        &an_answer_of(Some(FinishReason::ToolCalls), Vec::new()),
        VisionMode::Optional,
    )
    .expect("an answer that cannot be used");

    assert_eq!(unusable, UnusableAnswer::InvalidToolFinish { rejected_calls: 0 });
    assert_eq!(
        unusable.diagnostic().expect("a name for the terminal status").as_str(),
        "InvalidProviderCompletion"
    );
    assert_eq!(unusable.outcome(), PromptOutcome::InvalidToolFinish);
}

#[test]
fn an_answer_that_stopped_while_still_calling_says_how_many_were_rejected() {
    let unusable = UnusableAnswer::of(
        &an_answer_of(Some(FinishReason::Stop), vec![a_started_call()]),
        VisionMode::Optional,
    )
    .expect("an answer that cannot be used");

    assert_eq!(unusable, UnusableAnswer::InvalidToolFinish { rejected_calls: 1 });
}

#[test]
fn an_answer_that_owed_a_look_and_did_not_take_one_cannot_be_stepped_on() {
    let unusable = UnusableAnswer::of(
        &an_answer_of(Some(FinishReason::Stop), Vec::new()),
        VisionMode::Required,
    )
    .expect("an answer that cannot be used");

    assert_eq!(unusable, UnusableAnswer::MissingRequiredVisionCall);
    assert_eq!(
        unusable.diagnostic().expect("a name for the terminal status").as_str(),
        "RequiredVisionToolCallMissing"
    );
    assert_eq!(unusable.outcome(), PromptOutcome::RequiredVisionCallMissing);
}

#[test]
fn an_answer_that_took_the_look_it_owed_may_be_stepped_on() {
    assert!(
        UnusableAnswer::of(
            &an_answer_of(Some(FinishReason::ToolCalls), vec![a_started_call()]),
            VisionMode::Required,
        )
        .is_none()
    );
}

#[test]
fn an_answer_nothing_was_owed_by_may_be_stepped_on_saying_nothing() {
    assert!(
        UnusableAnswer::of(
            &an_answer_of(Some(FinishReason::Stop), Vec::new()),
            VisionMode::Optional,
        )
        .is_none()
    );
}

#[test]
fn an_answer_cut_off_by_the_token_ceiling_is_still_an_answer() {
    assert!(
        UnusableAnswer::of(
            &an_answer_of(Some(FinishReason::Length), Vec::new()),
            VisionMode::Optional,
        )
        .is_none()
    );
}

struct Streaming(Mutex<Vec<Result<StreamEvent, ProviderError>>>);

#[async_trait]
impl StreamProvider for Streaming {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let events = std::mem::take(&mut *self.0.lock().expect("the events are only taken once"));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn failure_of(provider: &dyn StreamProvider) -> ProviderError {
    let clock = clock();
    let cancel = CancelToken::new();
    let failure = block_on(stream_gateway_completion(
        provider,
        request(),
        attempt(&clock, &cancel),
        &mut Watching(|_| {}),
    ))
    .expect_err("the attempt fails");
    let AttemptFailureError::Provider { error, .. } = failure else {
        panic!("expected a provider failure");
    };
    error
}

fn unsent_connection_loss() -> ProviderError {
    ProviderError::Transport {
        message: "no route to host".into(),
        failure: NetworkFailure {
            cause: NetworkFailureCause::ConnectivityLost,
            delivery: Delivery::DefinitelyUnsent,
        },
    }
}

#[test]
fn a_stream_that_produced_output_before_failing_was_served() {
    let started = StreamEvent::ToolCallStarted {
        id: ToolCallId::new("call-1").expect("a printable call id"),
        name: ToolName::new("web_search").expect("a well-formed tool name"),
    };
    for first in [
        StreamEvent::Content("partial".into()),
        StreamEvent::Reasoning("hm".into()),
        started,
    ] {
        let error = failure_of(&Streaming(Mutex::new(vec![Ok(first), Err(unsent_connection_loss())])));
        assert_eq!(Settlement::of(&error), Settlement::Ambiguous);
        assert!(matches!(
            error,
            ProviderError::Transport { failure, .. }
                if failure.delivery == Delivery::PossiblySent
                    && failure.cause == NetworkFailureCause::TransportInterrupted
        ));
    }

    let error = failure_of(&Streaming(Mutex::new(vec![Err(unsent_connection_loss())])));
    assert_eq!(Settlement::of(&error), Settlement::Unbilled);
}

const MISSING_MODEL: &str = r#"{"error":{"code":"model_not_found","message":"no such model"}}"#;

#[test]
fn a_missing_model_is_refused_for_good_however_it_arrives() {
    let missing = || ProviderError::Upstream {
        status: 502,
        message: MISSING_MODEL.into(),
    };
    assert!(RefusedAttempt::of(&missing(), a_refusal_input(AttemptState { consumed: 1, limit: 5 })).is_none());
    for error in [
        failure_of(&Answering::with(Err(missing()))),
        failure_of(&Streaming(Mutex::new(vec![Err(missing())]))),
    ] {
        assert!(matches!(error, ProviderError::BadRequest(detail) if detail == MISSING_MODEL));
    }
}

#[test]
fn an_oversized_request_from_any_provider_reaches_recovery_as_a_413() {
    for detail in [
        r#"{"type":"error","error":{"type":"request_too_large","message":"too big"}}"#,
        "HTTP 413",
        "HTTP 413: payload rejected",
    ] {
        let error = failure_of(&Answering::with(Err(ProviderError::BadRequest(detail.into()))));
        assert!(matches!(error, ProviderError::Upstream { status: 413, message } if message == detail));
    }
    let error = failure_of(&Answering::with(Err(ProviderError::BadRequest(
        "HTTP 400: nope".into(),
    ))));
    assert!(matches!(error, ProviderError::BadRequest(_)));
}

#[test]
fn recovery_weighs_what_the_failed_attempt_streamed() {
    let failure = a_transport_failure(NetworkFailureCause::ConnectivityLost, Delivery::DefinitelyUnsent);
    let shown = StreamProgress {
        text_bytes: 8,
        attempt_text_bytes: 8,
        ..StreamProgress::default()
    };
    let account = FailedAttemptAccount::of(&failure, 0, FailureCause::ProviderUnavailable).after(shown);
    assert_eq!(account.delivery(), Delivery::PossiblySent);
    assert_eq!(account.cause(), FailureCause::TransportInterrupted);

    let recovery = a_recovery_of(
        &failure,
        AttemptRecoveryInput {
            progress: shown,
            ..a_failed_attempt()
        },
    );
    assert_eq!(recovery.decision().strategy, Strategy::ContinueResponse);
    assert!(!recovery.replay_safe());
}

#[test]
fn an_unsent_retry_keeps_what_an_earlier_attempt_left_behind() {
    let failure = a_transport_failure(NetworkFailureCause::TransportInterrupted, Delivery::DefinitelyUnsent);
    let earlier = StreamProgress {
        text_bytes: 8,
        ..StreamProgress::default()
    };
    let account = FailedAttemptAccount::of(&failure, 1, FailureCause::TransportInterrupted).after(earlier);
    assert_eq!(account.delivery(), Delivery::DefinitelyUnsent);

    let continuing = a_recovery_of(
        &failure,
        AttemptRecoveryInput {
            progress: earlier,
            recovering: Some(Strategy::ContinueResponse),
            ..a_failed_attempt()
        },
    );
    assert_eq!(continuing.decision().strategy, Strategy::ContinueResponse);

    for (tool, strategy) in [
        (ToolEvidence::Uncertain, Strategy::ReconcileTool),
        (ToolEvidence::Confirmed, Strategy::ContinueAfterConfirmedTool),
        (ToolEvidence::ProvenUnexecuted, Strategy::RegenerateTool),
    ] {
        let recovery = a_recovery_of(
            &failure,
            AttemptRecoveryInput {
                tool,
                recovering: Some(strategy),
                ..a_failed_attempt()
            },
        );
        assert_eq!(recovery.decision().strategy, strategy);
    }
}

#[test]
fn waiting_out_an_outage_does_not_release_an_uncertain_tool() {
    let recovery = a_recovery_of(
        &a_transport_failure(NetworkFailureCause::ConnectivityLost, Delivery::DefinitelyUnsent),
        AttemptRecoveryInput {
            tool: ToolEvidence::Uncertain,
            recovering: Some(Strategy::ReconcileTool),
            ..a_failed_attempt()
        },
    );
    assert_eq!(recovery.decision().strategy, Strategy::ReconcileTool);
    assert!(!recovery.decision().reserve_provider_attempt);
}
