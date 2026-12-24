use super::*;

const PARTIAL: &str = "The answer reached this point.";
const SENTINEL: &str = "This extra provider request must not be sent.";

struct Finishing {
    steps: Mutex<VecDeque<Vec<StreamEvent>>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl Finishing {
    fn with(mut steps: Vec<Vec<StreamEvent>>) -> Arc<Self> {
        steps.push(vec![finished(Some(SENTINEL), FinishReason::Stop)]);
        Arc::new(Self {
            steps: Mutex::new(steps.into()),
            requests: Mutex::default(),
        })
    }
}

#[async_trait]
impl StreamProvider for Finishing {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let events = self.steps.lock().unwrap().pop_front().expect("finite provider script");
        Ok(Box::pin(futures_util::stream::iter(events.into_iter().map(Ok))))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// A child started after its parent's run entered the wind-down: its report is already due.
fn report_already_due() -> crate::run_clock::RunClock {
    crate::run_clock::RunClock::new(std::time::Duration::ZERO, std::time::Duration::ZERO).for_subagent()
}

fn finished(content: Option<&str>, reason: FinishReason) -> StreamEvent {
    StreamEvent::Finished(Box::new(answering(content, reason)))
}

fn local_call() -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("must-not-run").unwrap(),
        ToolName::new("read_file").unwrap(),
        r#"{"path":"evidence.txt"}"#.into(),
    )
}

fn provider_call() -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::provider_executed(
        trogonai_harness_types::ToolCallId::new("completed-provider-read").unwrap(),
        ToolName::new("read_file").unwrap(),
        "{}".into(),
        "already completed evidence".into(),
    )
}

fn assert_bounded_failure(rig: &Rig, provider: &Finishing, requests: usize, trace: &str) {
    assert_eq!(provider.requests.lock().unwrap().len(), requests);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.traced().contains(trace), "{}", rig.traced());
    assert!(!rig.said.text().contains(SENTINEL));
    assert!(!rig.said.operational().iter().any(|text| text.trim() == "Done."));
}

#[test]
fn content_filter_without_an_answer_fails_after_one_request() {
    let rig = Rig::new();
    let provider = Finishing::with(vec![vec![finished(None, FinishReason::ContentFilter)]]);
    let result = rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()));
    assert!(matches!(
        result,
        Err(TurnExecutionError::Attempting(
            crate::attempt_loop::AttemptLoopError::ProviderFailed(
                crate::provider_failure_ending::ProviderFailureEndError::ModelFailed
            )
        ))
    ));
    assert_bounded_failure(&rig, &provider, 1, "outcome_kind=content_filter");
}

#[test]
fn partial_content_filter_output_does_not_become_success_or_a_retry() {
    for stream_text in [false, true] {
        let rig = Rig::new();
        let mut events = Vec::new();
        if stream_text {
            events.push(StreamEvent::Content(PARTIAL.into()));
        }
        events.push(finished(Some(PARTIAL), FinishReason::ContentFilter));
        let provider = Finishing::with(vec![events]);
        let result = rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()));
        assert!(matches!(
            result,
            Err(TurnExecutionError::Attempting(
                crate::attempt_loop::AttemptLoopError::ProviderFailed(
                    crate::provider_failure_ending::ProviderFailureEndError::ModelFailed
                )
            ))
        ));
        assert_bounded_failure(&rig, &provider, 1, "outcome_kind=content_filter");
        if stream_text {
            assert!(rig.said.text().contains(PARTIAL));
        }
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn content_filter_cannot_dispatch_a_local_call_from_its_failed_completion() {
    let mut rig = Rig::new();
    // Nothing runs: the tools only have to be there to be called.
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(
        &trogonai_harness_host::memory::MemoryFileSystem::new(),
        "/w",
    );
    let provider = Finishing::with(vec![vec![StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![local_call()],
        ..answering(Some(PARTIAL), FinishReason::ContentFilter)
    }))]]);
    let result = rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()));
    assert!(matches!(
        result,
        Err(TurnExecutionError::Attempting(
            crate::attempt_loop::AttemptLoopError::ProviderFailed(
                crate::provider_failure_ending::ProviderFailureEndError::ModelFailed
            )
        ))
    ));
    assert_bounded_failure(&rig, &provider, 1, "outcome_kind=content_filter");
    assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
    assert!(rig.closing.finished.lock().unwrap().is_empty());
}

#[test]
fn content_filter_preserves_a_prior_completed_provider_call_result_pair() {
    let rig = Rig::new();
    let provider = Finishing::with(vec![
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![provider_call()],
            ..answering(None, FinishReason::ToolCalls)
        }))],
        vec![finished(Some(PARTIAL), FinishReason::ContentFilter)],
    ]);
    let result = rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()));
    assert!(matches!(
        result,
        Err(TurnExecutionError::Attempting(
            crate::attempt_loop::AttemptLoopError::ProviderFailed(
                crate::provider_failure_ending::ProviderFailureEndError::ModelFailed
            )
        ))
    ));
    assert_bounded_failure(&rig, &provider, 2, "outcome_kind=content_filter");
    let requests = provider.requests.lock().unwrap();
    assert!(requests[1].messages.iter().any(|message| matches!(message,
        Message::ToolResult {tool_call_id, content, status: trogonai_harness_types::ToolStatus::Success, ..}
        if tool_call_id == &provider_call().id && content == "already completed evidence"
    )));
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("failed turn retains completed work")
    };
    assert_eq!(answer.execution.tool_steps.len(), 1);
    let step = &answer.execution.tool_steps[0];
    assert_eq!(step.tool_calls, [provider_call()]);
    assert_eq!(step.tool_results.len(), 1);
    assert_eq!(step.tool_results[0].call, provider_call().id);
    assert_eq!(step.tool_results[0].output, "already completed evidence");
    assert_eq!(
        step.tool_results[0].status,
        trogonai_harness_types::PersistedToolStatus::Success
    );
    assert!(step.tool_results[0].provider_native);
}

#[test]
fn recognized_other_without_calls_keeps_its_explicit_nonblank_answer_policy() {
    let rig = Rig::new();
    let provider = Finishing::with(vec![vec![finished(Some(PARTIAL), FinishReason::Other)]]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(*rig.closing.dispositions.lock().unwrap(), [None]);
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    assert_eq!(restored.assistant_text(), Some(PARTIAL));
    assert!(rig.traced().contains("outcome_kind=assistant"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn recognized_other_with_calls_is_refused_without_dispatch_or_retry() {
    let mut rig = Rig::new();
    // Nothing runs: the tools only have to be there to be called.
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(
        &trogonai_harness_host::memory::MemoryFileSystem::new(),
        "/w",
    );
    let provider = Finishing::with(vec![vec![StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![local_call()],
        ..answering(None, FinishReason::Other)
    }))]]);
    let result = rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()));
    assert!(matches!(
        result,
        Err(TurnExecutionError::Unusable(UnusableAnswer::InvalidToolFinish {
            rejected_calls: 1
        }))
    ));
    assert_bounded_failure(&rig, &provider, 1, "outcome_kind=invalid_tool_finish");
    assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
    assert!(rig.closing.finished.lock().unwrap().is_empty());
}

#[test]
fn recognized_other_with_no_output_still_fails_as_a_fresh_empty_turn() {
    let rig = Rig::new();
    let provider = Finishing::with(vec![vec![finished(None, FinishReason::Other)]]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_bounded_failure(&rig, &provider, 1, "outcome_kind=empty_response");
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    assert!(finished[0].turn.assistant_text().unwrap().contains("no answer"));
}

#[test]
fn a_length_limited_answer_without_calls_retains_its_presentation_tag_and_text() {
    for stream_text in [false, true] {
        let rig = Rig::new();
        let mut events = Vec::new();
        if stream_text {
            events.push(StreamEvent::Content(PARTIAL.into()));
        }
        events.push(finished(Some(PARTIAL), FinishReason::Length));
        let provider = Finishing::with(vec![events]);
        rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .unwrap();
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        assert_eq!(
            *rig.closing.dispositions.lock().unwrap(),
            [Some(Disposition::LengthLimited)]
        );
        let finished = rig.closing.finished.lock().unwrap();
        assert_eq!(finished.len(), 1);
        let restored = trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(
            &finished[0].turn,
        ))
        .unwrap();
        assert_eq!(restored.assistant_text(), Some(PARTIAL));
        assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
        assert!(!rig.said.text().contains(SENTINEL));
    }
}

#[test]
fn a_route_without_a_catalog_limit_asks_for_a_bounded_reply() {
    for (window, advertised, expected) in [
        (None, None, Some(32_768)),
        (Some(65_536), None, Some(8_192)),
        (Some(200_000), Some(8_000), Some(8_000)),
    ] {
        let mut rig = Rig::new();
        rig.catalog.capabilities = Some(Capabilities::resolve(
            "rust/test1",
            Some(&trogonai_harness_gateway::GatewayMetadata {
                context_window: window.and_then(std::num::NonZeroU32::new),
                max_output_tokens: advertised.and_then(std::num::NonZeroU32::new),
                ..Default::default()
            }),
        ));
        let provider = Finishing::with(vec![vec![finished(Some("Answer"), FinishReason::Stop)]]);
        rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .unwrap();
        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].options.max_output_tokens, expected, "window {window:?}");
    }
}

#[test]
fn an_empty_length_limited_reply_says_why_instead_of_done() {
    let rig = Rig::new();
    let provider = Finishing::with(vec![vec![finished(None, FinishReason::Length)]]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(
        rig.closing.finished.lock().unwrap()[0].turn.assistant_text(),
        Some("The reply ran out of output tokens before any text.")
    );
    assert!(!rig.said.operational().iter().any(|line| line.trim() == "Done."));
}

#[test]
fn an_empty_limited_provider_replay_keeps_the_explanation_in_durable_history() {
    let rig = Rig::new();
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::Codex;
    let provider = Finishing::with(vec![vec![StreamEvent::Finished(Box::new(ProviderCompletion {
        provider_state_json: Some("[]".to_owned()),
        ..answering(None, FinishReason::Length)
    }))]]);
    rig.run(&a_config(), &job, &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(
        rig.closing.finished.lock().unwrap()[0].turn.assistant_text(),
        Some("The reply ran out of output tokens before any text.")
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_cut_off_local_call_is_resent_without_entering_history_or_running() {
    let mut rig = Rig::new();
    // Nothing runs: the tools only have to be there to be called.
    rig.registry = crate::turn_execution::tests::registry_with_file_tools(
        &trogonai_harness_host::memory::MemoryFileSystem::new(),
        "/w",
    );
    // The cut-off reply is resent at a lower effort the catalog offers.
    rig.catalog.capabilities = Some(Capabilities::resolve(
        "rust/test1",
        Some(&trogonai_harness_gateway::GatewayMetadata {
            reasoning: trogonai_harness_gateway::Reasoning::declared(
                true,
                trogonai_harness_gateway::ReasoningEfforts::new(["low".parse().unwrap(), "high".parse().unwrap()]),
            ),
            ..Default::default()
        }),
    ));
    let reports = Arc::new(ReplyUsageRecorder::default());
    rig.usage = Some(reports.clone());
    let first_usage = trogonai_harness_types::ProviderUsage {
        input_tokens: Some(9),
        output_tokens: Some(8_000),
        ..Default::default()
    };
    let second_usage = trogonai_harness_types::ProviderUsage {
        input_tokens: Some(9),
        output_tokens: Some(5),
        ..Default::default()
    };
    let mut call = local_call();
    call.arguments_json = r#"{"path":"evidence"#.into();
    let provider = Finishing::with(vec![
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![call],
            usage: first_usage,
            ..answering(None, FinishReason::Length)
        }))],
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            usage: second_usage,
            ..answering(Some("Recovered answer"), FinishReason::Stop)
        }))],
    ]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(*reports.0.lock().unwrap(), [first_usage, second_usage]);
    assert_eq!(requests[1].options.max_output_tokens, Some(32_768));
    let wire = trogonai_harness_gateway::request_body::request_body(&requests[1]).unwrap();
    let wire: serde_json::Value = serde_json::from_str(&wire).unwrap();
    assert_eq!(wire["maxOutputTokens"], 32_768);
    assert!(!wire.to_string().contains("must-not-run"));
    assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
    assert_eq!(
        rig.closing.finished.lock().unwrap()[0].turn.assistant_text(),
        Some("Recovered answer")
    );
}

#[test]
fn a_catalog_capped_empty_answer_is_resent_once_at_lower_effort() {
    let mut rig = Rig::new();
    rig.catalog.capabilities = Some(Capabilities::resolve(
        "rust/test1",
        Some(&trogonai_harness_gateway::GatewayMetadata {
            max_output_tokens: std::num::NonZeroU32::new(8_000),
            reasoning: trogonai_harness_gateway::Reasoning::declared(
                true,
                trogonai_harness_gateway::ReasoningEfforts::new([
                    "none".parse().unwrap(),
                    "low".parse().unwrap(),
                    "high".parse().unwrap(),
                ]),
            ),
            ..Default::default()
        }),
    ));
    let provider = Finishing::with(vec![
        vec![finished(None, FinishReason::Length)],
        vec![finished(Some("Recovered answer"), FinishReason::Stop)],
    ]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].options.provider.reasoning, None);
    assert_eq!(
        requests[1]
            .options
            .provider
            .reasoning
            .as_ref()
            .map(trogonai_harness_types::EffortName::as_str),
        Some("low")
    );
    assert_eq!(requests[1].options.max_output_tokens, Some(8_000));
    let bodies = requests
        .iter()
        .map(|request| {
            serde_json::from_str::<serde_json::Value>(
                &trogonai_harness_gateway::request_body::request_body(request).unwrap(),
            )
            .unwrap()
        })
        .collect::<Vec<_>>();
    assert!(bodies[0].get("reasoning").is_none());
    assert_eq!(bodies[1]["reasoning"], "low");
    assert_eq!(bodies[1]["maxOutputTokens"], 8_000);
}

fn rig_with_efforts() -> Rig {
    let mut rig = Rig::new();
    rig.catalog.capabilities = Some(Capabilities::resolve(
        "rust/test1",
        Some(&trogonai_harness_gateway::GatewayMetadata {
            max_output_tokens: std::num::NonZeroU32::new(8_000),
            reasoning: trogonai_harness_gateway::Reasoning::declared(
                true,
                trogonai_harness_gateway::ReasoningEfforts::new([
                    "none".parse().unwrap(),
                    "minimal".parse().unwrap(),
                    "low".parse().unwrap(),
                    "high".parse().unwrap(),
                ]),
            ),
            ..Default::default()
        }),
    ));
    rig
}

#[test]
fn a_lower_effort_resend_does_not_resend_itself_or_execute_either_cut_call() {
    let rig = rig_with_efforts();
    let cut = || {
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![local_call()],
            ..answering(None, FinishReason::Length)
        }))]
    };
    let provider = Finishing::with(vec![cut(), cut()]);
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
}

#[test]
fn a_lower_effort_resend_restores_the_configured_effort_after_a_tool_step() {
    let rig = rig_with_efforts();
    let provider = Finishing::with(vec![
        vec![finished(None, FinishReason::Length)],
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![provider_call()],
            ..answering(None, FinishReason::ToolCalls)
        }))],
        vec![finished(Some("Recovered answer"), FinishReason::Stop)],
    ]);
    let mut config = a_config();
    config.settings.effort = "high".parse().unwrap();
    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let efforts = requests
        .iter()
        .map(|request| {
            request
                .options
                .provider
                .reasoning
                .as_ref()
                .map(trogonai_harness_types::EffortName::as_str)
        })
        .collect::<Vec<_>>();
    assert_eq!(efforts, [Some("high"), Some("low"), Some("high")]);
}

#[test]
fn length_resend_never_repeats_a_provider_effect_or_visible_answer() {
    for (content, calls) in [(None, vec![provider_call()]), (Some(PARTIAL), vec![local_call()])] {
        let rig = rig_with_efforts();
        let provider = Finishing::with(vec![vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: calls,
            ..answering(content, FinishReason::Length)
        }))]]);
        rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .unwrap();
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
        assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
    }
}

#[test]
fn length_resend_does_not_raise_an_already_lower_effort_or_exceed_the_step_budget() {
    for effort in ["none", "minimal", "low"] {
        let rig = rig_with_efforts();
        let provider = Finishing::with(vec![vec![finished(None, FinishReason::Length)]]);
        let mut config = a_config();
        config.settings.effort = effort.parse().unwrap();
        rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();
        assert_eq!(provider.requests.lock().unwrap().len(), 1);
    }
    let rig = rig_with_efforts();
    let provider = Finishing::with(vec![vec![finished(None, FinishReason::Length)]]);
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(1);
    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();
    assert_eq!(provider.requests.lock().unwrap().len(), 1);
}

/// A provider-executed call, so a step does tool work without dispatching anything locally.
fn provider_step(id: &str) -> Vec<StreamEvent> {
    vec![StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![trogonai_harness_types::ToolCall::provider_executed(
            trogonai_harness_types::ToolCallId::new(id).unwrap(),
            ToolName::new("read_file").unwrap(),
            "{}".into(),
            "already completed evidence".into(),
        )],
        ..answering(None, FinishReason::ToolCalls)
    }))]
}

fn told(request: &ProviderRequest, text: &str) -> bool {
    request
        .messages
        .iter()
        .any(|message| message.content().is_some_and(|content| content.contains(text)))
}

/// Whether a request sends back an assistant message with neither text nor calls.
fn carries_an_empty_reply(request: &ProviderRequest) -> bool {
    request
        .messages
        .iter()
        .any(|message| matches!(message, Message::Assistant { content: None, tool_calls, .. } if tool_calls.is_empty()))
}

fn told_to_wrap_up(request: &ProviderRequest) -> bool {
    told(request, crate::runtime_config::STEP_LIMIT_WRAP_UP_GUIDANCE)
}

/// Runs a turn offered the rig's real registry, so a request that withholds
/// tools is told apart from one that never had any to offer.
fn run_offering_tools(rig: &Rig, config: &RuntimeConfig, provider: &Arc<Finishing>) {
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |tools| {
        rig.run_with_tools(
            config,
            &a_named_job(),
            &Serving(provider.clone()),
            &VerifiedAttachments::none(),
            Some(tools),
        )
        .unwrap();
    });
}

const WRAP_UP_SUMMARY: &str = "Read two files; the third is still unread.";

#[test]
fn a_wrapping_up_turn_spends_its_last_step_summarizing_without_calling_tools_and_completes() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps =
        crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(3)).wrapping_up();
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        provider_step("p-2"),
        vec![finished(Some(WRAP_UP_SUMMARY), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3, "the wrap-up is one of the budget's steps");
    assert!(!requests[1].tools.is_empty());
    assert!(!told_to_wrap_up(&requests[1]));
    assert_eq!(requests[2].tools, requests[1].tools, "the cached tool list stays");
    assert_eq!(
        requests[2].tool_choice,
        trogonai_harness_contracts::provider::ToolChoice::None
    );
    assert!(told_to_wrap_up(&requests[2]));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    let kept = finished[0].turn.assistant_text().unwrap_or_default();
    assert!(kept.starts_with(WRAP_UP_SUMMARY), "{kept}");
    assert!(kept.ends_with(crate::runtime_config::STEP_LIMIT_WRAP_UP_MARK), "{kept}");
}

#[test]
fn a_turn_with_a_step_limit_is_told_it_before_the_wrap_up() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps =
        crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(3)).wrapping_up();
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        provider_step("p-2"),
        vec![finished(Some(WRAP_UP_SUMMARY), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    let requests = provider.requests.lock().unwrap();
    let step_notes = |request: &ProviderRequest| {
        request
            .messages
            .iter()
            .filter(|message| {
                message
                    .content()
                    .is_some_and(|content| content.contains("steps for this task"))
            })
            .count()
    };
    assert!(
        requests[0].messages.iter().any(|message| message
            .content()
            .is_some_and(|content| content.contains("You have 2 steps for this task"))),
        "the first step is told the limit"
    );
    assert_eq!(
        step_notes(&requests[1]),
        1,
        "a note is not repeated before the wind-down"
    );
    assert_eq!(step_notes(&requests[2]), 1, "the wrap-up adds no step note of its own");
}

#[test]
fn a_subagent_whose_report_is_due_summarizes_without_calling_tools_and_completes() {
    let rig = Rig::new();
    let mut config = a_config();
    config.run_clock = Some(report_already_due());
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![finished(Some(WRAP_UP_SUMMARY), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2, "the step after the first is the report");
    assert!(!requests[0].tools.is_empty());
    assert_eq!(requests[1].tools, requests[0].tools, "the cached tool list stays");
    assert_eq!(
        requests[1].tool_choice,
        trogonai_harness_contracts::provider::ToolChoice::None
    );
    assert!(told(&requests[1], crate::runtime_config::REPORT_DUE_WRAP_UP_GUIDANCE));
    let time_notes = |request: &ProviderRequest| {
        request
            .messages
            .iter()
            .filter(|message| {
                message
                    .content()
                    .is_some_and(|content| content.contains("Your report is due in"))
            })
            .count()
    };
    assert_eq!(
        time_notes(&requests[1]),
        time_notes(&requests[0]),
        "the last word adds no time note of its own"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    let kept = finished[0].turn.assistant_text().unwrap_or_default();
    assert!(kept.starts_with(WRAP_UP_SUMMARY), "{kept}");
    assert!(kept.ends_with(crate::runtime_config::REPORT_DUE_WRAP_UP_MARK), "{kept}");
}

#[test]
fn a_turn_that_fails_at_its_limit_still_fails_with_its_tools_offered_to_the_end() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps = crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(2));
    let provider = Finishing::with(vec![provider_step("p-1"), provider_step("p-2")]);

    run_offering_tools(&rig, &config, &provider);

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(!requests[1].tools.is_empty());
    assert!(!told_to_wrap_up(&requests[1]));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.said.text().contains(&config.steps.notice));
    assert!(rig.traced().contains("step_limit_reached"), "{}", rig.traced());
}

/// `event`, reporting that its reply used `input` input and 100 output tokens.
fn using_tokens(mut event: StreamEvent, input: u64) -> StreamEvent {
    if let StreamEvent::Finished(completion) = &mut event {
        completion.usage = trogonai_harness_types::ProviderUsage {
            input_tokens: Some(input),
            output_tokens: Some(100),
            ..Default::default()
        };
    }
    event
}

/// A step of provider-executed tool work whose reply used 700 tokens.
fn costly_provider_step(id: &str) -> Vec<StreamEvent> {
    provider_step(id)
        .into_iter()
        .map(|event| using_tokens(event, 600))
        .collect()
}

fn costly_tool_work() -> Vec<Vec<StreamEvent>> {
    vec![
        costly_provider_step("p-1"),
        costly_provider_step("p-2"),
        costly_provider_step("p-3"),
    ]
}

#[test]
fn a_turn_stops_once_its_replies_have_used_the_token_budget() {
    let rig = Rig::new();
    let mut config = a_config();
    config.turn_tokens = trogonai_harness_config::MaxTurnTokens::from_count(1000);
    let provider = Finishing::with(costly_tool_work());

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(
        provider.requests.lock().unwrap().len(),
        2,
        "700 tokens leave room for a second reply, 1400 leave none for a third"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let notice = crate::constants::token_limit_notice(1000);
    assert!(rig.said.text().contains(&notice), "{}", rig.said.text());
    assert!(!rig.said.text().contains(SENTINEL));
    assert!(rig.traced().contains("outcome_kind=token_limit"), "{}", rig.traced());
}

#[test]
fn a_turn_without_a_token_budget_runs_on_whatever_its_replies_use() {
    let rig = Rig::new();
    let config = a_config();
    let provider = Finishing::with(costly_tool_work());

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(provider.requests.lock().unwrap().len(), 4);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(!rig.traced().contains("outcome_kind=token_limit"), "{}", rig.traced());
}

#[test]
fn a_subagent_that_calls_a_tool_when_its_report_is_due_ends_saying_so() {
    let rig = Rig::new();
    let mut config = a_config();
    config.run_clock = Some(report_already_due());
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![local_call()],
            ..answering(None, FinishReason::ToolCalls)
        }))],
    ]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        rig.said.text().contains(crate::constants::REPORT_DUE_FALLBACK),
        "{}",
        rig.said.text()
    );
    assert!(!rig.said.text().contains(&config.steps.notice));
    assert!(rig.traced().contains("report_due_tool_rejected"), "{}", rig.traced());
}

#[test]
fn a_subagent_whose_due_report_comes_back_empty_is_asked_for_it_once_more() {
    let rig = Rig::new();
    let mut config = a_config();
    config.run_clock = Some(report_already_due());
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![finished(None, FinishReason::Stop)],
        vec![finished(Some(WRAP_UP_SUMMARY), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3, "one more ask after the empty report");
    assert_eq!(requests[2].tools, requests[0].tools, "the cached tool list stays");
    assert_eq!(
        requests[2].tool_choice,
        trogonai_harness_contracts::provider::ToolChoice::None
    );
    assert!(told(&requests[2], crate::constants::REPORT_DUE_SILENT_RETRY));
    assert!(told(&requests[2], crate::runtime_config::REPORT_DUE_WRAP_UP_GUIDANCE));
    assert!(
        !carries_an_empty_reply(&requests[2]),
        "the empty reply is not sent back"
    );
    assert!(rig.traced().contains("last_word_asked_again"), "{}", rig.traced());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    let kept = finished[0].turn.assistant_text().unwrap_or_default();
    assert!(kept.starts_with(WRAP_UP_SUMMARY), "{kept}");
    assert!(kept.ends_with(crate::runtime_config::REPORT_DUE_WRAP_UP_MARK), "{kept}");
}

#[test]
fn a_due_report_asked_again_on_the_wrap_up_step_keeps_its_own_mark() {
    let rig = Rig::new();
    let mut config = a_config();
    config.run_clock = Some(report_already_due());
    config.steps =
        crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(3)).wrapping_up();
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![finished(None, FinishReason::Stop)],
        vec![finished(Some(WRAP_UP_SUMMARY), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert!(told(&requests[2], crate::runtime_config::REPORT_DUE_WRAP_UP_GUIDANCE));
    assert!(!told_to_wrap_up(&requests[2]));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    let kept = finished[0].turn.assistant_text().unwrap_or_default();
    assert!(kept.ends_with(crate::runtime_config::REPORT_DUE_WRAP_UP_MARK), "{kept}");
}

#[test]
fn a_due_report_on_the_last_step_that_comes_back_empty_ends_saying_so() {
    let rig = Rig::new();
    let mut config = a_config();
    config.run_clock = Some(report_already_due());
    config.steps = crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(2));
    let provider = Finishing::with(vec![provider_step("p-1"), vec![finished(None, FinishReason::Stop)]]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(
        provider.requests.lock().unwrap().len(),
        2,
        "no step is left to ask again"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        rig.said.text().contains(crate::constants::REPORT_DUE_FALLBACK),
        "{}",
        rig.said.text()
    );
    assert!(!rig.said.text().contains(&config.steps.notice));
}

#[test]
fn a_subagent_whose_due_report_comes_back_empty_twice_ends_saying_so() {
    let rig = Rig::new();
    let mut config = a_config();
    config.run_clock = Some(report_already_due());
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![finished(None, FinishReason::Stop)],
        vec![finished(None, FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(provider.requests.lock().unwrap().len(), 3, "asked once more, not again");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(
        rig.said.text().contains(crate::constants::REPORT_DUE_FALLBACK),
        "{}",
        rig.said.text()
    );
}

#[test]
fn a_wrap_up_that_calls_a_tool_anyway_ends_as_the_step_limit_would_have() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps =
        crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(2)).wrapping_up();
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![local_call()],
            ..answering(None, FinishReason::ToolCalls)
        }))],
    ]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.said.text().contains(&config.steps.notice));
    assert!(
        rig.traced().contains("step_limit_wrap_up_tool_rejected"),
        "{}",
        rig.traced()
    );
    let finished = rig.closing.finished.lock().unwrap();
    let kept = finished[0].turn.assistant_text().unwrap_or_default();
    assert!(!kept.contains(crate::runtime_config::STEP_LIMIT_WRAP_UP_MARK), "{kept}");
}

#[test]
fn a_wrap_up_that_says_nothing_ends_as_the_step_limit_would_have() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps =
        crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(2)).wrapping_up();
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![finished(Some("   "), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.said.text().contains(&config.steps.notice));
}

/// A tool step that read a file, first saying `narration` when there is any.
fn narrated_provider_step(narration: Option<&str>) -> Vec<StreamEvent> {
    vec![StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![provider_call()],
        ..answering(narration, FinishReason::ToolCalls)
    }))]
}

const ACCOUNT: &str = "Read the file; nothing in it needs changing.";

/// Runs a turn whose model takes `first` as its tool step, ends with an empty
/// answer, and answers whatever it is asked next with [`ACCOUNT`].
fn ending_empty_after(first: Vec<StreamEvent>) -> (Rig, Arc<Finishing>) {
    let rig = Rig::new();
    let provider = Finishing::with(vec![
        first,
        vec![finished(None, FinishReason::Stop)],
        vec![finished(Some(ACCOUNT), FinishReason::Stop)],
    ]);
    run_offering_tools(&rig, &a_config(), &provider);
    (rig, provider)
}

fn assert_asked_what_it_did(rig: &Rig, provider: &Finishing) {
    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 3, "one ask after the empty answer");
    assert!(told(&requests[2], crate::constants::SUMMARIZE_WHAT_YOU_DID));
    assert!(
        !carries_an_empty_reply(&requests[2]),
        "the empty answer is not sent back"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished[0].turn.assistant_text().unwrap_or_default(), ACCOUNT);
}

#[test]
fn an_empty_answer_after_one_silent_tool_step_is_asked_what_it_did() {
    let (rig, provider) = ending_empty_after(provider_step("p-1"));

    assert_asked_what_it_did(&rig, &provider);
}

#[test]
fn an_empty_answer_after_a_narrated_tool_step_is_asked_what_it_did() {
    let (rig, provider) = ending_empty_after(narrated_provider_step(Some("Let me read it.")));

    assert_asked_what_it_did(&rig, &provider);
}

/// A tool step whose note before the call came back as a progress-update
/// thinking block, as Claude Opus 5.5 writes it, with no text of its own.
fn tool_step_narrated_in_thinking() -> Vec<StreamEvent> {
    let mut step = vec![StreamEvent::Reasoning("Reading the file next.".to_owned())];
    step.extend(narrated_provider_step(None));
    step
}

#[test]
fn an_answer_after_a_tool_step_narrated_in_thinking_settles_without_asking() {
    let rig = Rig::new();
    let provider = Finishing::with(vec![
        tool_step_narrated_in_thinking(),
        vec![finished(Some(ACCOUNT), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &a_config(), &provider);

    assert_eq!(provider.requests.lock().unwrap().len(), 2, "nothing is asked");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn an_empty_answer_after_a_tool_step_narrated_in_thinking_is_asked_what_it_did() {
    let (rig, provider) = ending_empty_after(tool_step_narrated_in_thinking());

    assert_asked_what_it_did(&rig, &provider);
}

#[test]
fn an_empty_answer_on_the_last_step_completes_without_asking_what_it_did() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(2);
    let provider = Finishing::with(vec![provider_step("p-1"), vec![finished(None, FinishReason::Stop)]]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(provider.requests.lock().unwrap().len(), 2, "no step is left to ask in");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

/// `event`, reporting that its reply used 1200 tokens, more than a 1000-token budget.
fn over_budget(event: StreamEvent) -> StreamEvent {
    using_tokens(event, 1100)
}

#[test]
fn a_failed_reply_that_spends_the_token_budget_is_not_retried() {
    let rig = Rig::new();
    let mut config = a_config();
    config.turn_tokens = trogonai_harness_config::MaxTurnTokens::from_count(1000);
    let provider = Finishing::with(vec![
        vec![over_budget(finished(None, FinishReason::ProviderError))],
        vec![finished(Some(SENTINEL), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(
        provider.requests.lock().unwrap().len(),
        1,
        "no recovery request past the budget"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(rig.traced().contains("outcome_kind=token_limit"), "{}", rig.traced());
}

#[test]
fn an_empty_answer_that_spends_the_token_budget_completes_without_asking_what_it_did() {
    let rig = Rig::new();
    let mut config = a_config();
    config.turn_tokens = trogonai_harness_config::MaxTurnTokens::from_count(1000);
    let provider = Finishing::with(vec![
        provider_step("p-1"),
        vec![over_budget(finished(None, FinishReason::Stop))],
        vec![finished(Some(ACCOUNT), FinishReason::Stop)],
    ]);

    run_offering_tools(&rig, &config, &provider);

    assert_eq!(
        provider.requests.lock().unwrap().len(),
        2,
        "no budget is left to ask in"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}
