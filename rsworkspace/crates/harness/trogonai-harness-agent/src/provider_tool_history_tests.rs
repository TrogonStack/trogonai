use super::*;

const PROVIDER_RESULT: &str = "result supplied by the provider";

struct ProviderScript {
    answers: Mutex<VecDeque<Result<ProviderCompletion, ProviderError>>>,
    requests: Mutex<Vec<ProviderRequest>>,
    stream_text: bool,
    cancel_second_request: Option<trogonai_harness_host::CancelToken>,
}

impl ProviderScript {
    fn with(answers: Vec<Result<ProviderCompletion, ProviderError>>, stream_text: bool) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            requests: Mutex::default(),
            stream_text,
            cancel_second_request: None,
        })
    }
}

#[async_trait]
impl StreamProvider for ProviderScript {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let count = {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request);
            requests.len()
        };
        if count == 2
            && let Some(cancel) = &self.cancel_second_request
        {
            cancel.cancel();
            return Err(ProviderError::Cancelled);
        }
        let completion = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .expect("no unplanned provider request")?;
        let mut events = Vec::new();
        if self.stream_text
            && let Some(text) = &completion.content
        {
            events.push(Ok(StreamEvent::Content(text.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn provider_answer(result: &str, finish: FinishReason, content: Option<&str>) -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: vec![trogonai_harness_types::ToolCall::provider_executed(
            trogonai_harness_types::ToolCallId::new("provider-call").unwrap(),
            trogonai_harness_types::ToolName::new("peek_file").unwrap(),
            "{}".into(),
            result.into(),
        )],
        ..answering(content, finish)
    }
}

fn assert_pair(messages: &[Message], expected_output: &str, expected_status: trogonai_harness_types::ToolStatus) {
    let mut calls = 0;
    let mut results = 0;
    for message in messages {
        match message {
            Message::Assistant { tool_calls, .. } => {
                calls += tool_calls
                    .iter()
                    .filter(|call| call.id.as_str() == "provider-call")
                    .count();
            }
            Message::ToolResult {
                tool_call_id,
                content,
                status,
                ..
            } if tool_call_id.as_str() == "provider-call" => {
                results += 1;
                assert_eq!(content, expected_output);
                assert_eq!(*status, expected_status);
            }
            _ => {}
        }
    }
    assert_eq!(calls, 1, "provider call must be recorded exactly once");
    assert_eq!(results, 1, "provider result must accompany its call");
}

fn assert_durable_pair(rig: &Rig, output: &str, status: trogonai_harness_types::ToolStatus) {
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .expect("provider execution must survive durable encoding");
    let mut messages = Vec::new();
    trogonai_harness_session::append_history_messages(&mut messages, &[restored]);
    assert_pair(&messages, output, status);
}

#[test]
fn successful_provider_tools_reach_continuation_and_durable_history_without_local_execution() {
    for stream_text in [false, true] {
        let rig = Rig::new();
        let provider = ProviderScript::with(
            vec![
                Ok(provider_answer(
                    PROVIDER_RESULT,
                    FinishReason::ToolCalls,
                    Some("Provider supplied evidence."),
                )),
                Ok(answering(Some("Verified answer."), FinishReason::Stop)),
            ],
            stream_text,
        );
        rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .unwrap();

        let requests = provider.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_pair(
            &requests[1].messages,
            PROVIDER_RESULT,
            trogonai_harness_types::ToolStatus::Success,
        );
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        assert_durable_pair(&rig, PROVIDER_RESULT, trogonai_harness_types::ToolStatus::Success);
    }
}

#[test]
fn failed_provider_tool_results_keep_their_failure_status_instead_of_running_locally() {
    let output = r#"{"error":{"type":"tool_execution_failed","message":"upstream refused"}}"#;
    let rig = Rig::new();
    let provider = ProviderScript::with(
        vec![
            Ok(provider_answer(output, FinishReason::ToolCalls, None)),
            Ok(answering(Some("The provider tool failed."), FinishReason::Stop)),
        ],
        true,
    );
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();

    let requests = provider.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_pair(&requests[1].messages, output, trogonai_harness_types::ToolStatus::Error);
    assert_durable_pair(&rig, output, trogonai_harness_types::ToolStatus::Error);
}

#[test]
fn repeating_a_successfully_recorded_provider_call_does_not_duplicate_its_result() {
    let rig = Rig::new();
    let provider = ProviderScript::with(
        vec![
            Ok(provider_answer(PROVIDER_RESULT, FinishReason::ToolCalls, None)),
            Ok(provider_answer(
                PROVIDER_RESULT,
                FinishReason::ToolCalls,
                Some("Final answer from the retained result."),
            )),
        ],
        false,
    );
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();

    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_durable_pair(&rig, PROVIDER_RESULT, trogonai_harness_types::ToolStatus::Success);
}

#[test]
fn a_later_provider_failure_retains_the_successful_provider_tool_result() {
    let rig = Rig::new();
    let provider = ProviderScript::with(
        vec![
            Ok(provider_answer(PROVIDER_RESULT, FinishReason::ToolCalls, None)),
            Err(ProviderError::BadRequest("request refused".into())),
        ],
        true,
    );
    rig.run(&a_config(), &a_named_job(), &Serving(provider)).unwrap();

    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert_durable_pair(&rig, PROVIDER_RESULT, trogonai_harness_types::ToolStatus::Success);
}

#[test]
fn cancellation_on_the_next_request_retains_the_prior_provider_tool_result() {
    let rig = Rig::new();
    let config = a_config();
    let mut provider = ProviderScript::with(
        vec![Ok(provider_answer(PROVIDER_RESULT, FinishReason::ToolCalls, None))],
        false,
    );
    Arc::get_mut(&mut provider).unwrap().cancel_second_request = Some(config.cancel.clone());
    rig.run(&config, &a_named_job(), &Serving(provider)).unwrap();

    assert_eq!(rig.ended(), [TurnPresentationOutcome::Interrupted]);
    assert_durable_pair(&rig, PROVIDER_RESULT, trogonai_harness_types::ToolStatus::Success);
}

#[test]
fn provider_failure_recovery_still_materializes_a_confirmed_result_once() {
    let rig = Rig::new();
    let provider = ProviderScript::with(
        vec![
            Ok(provider_answer(PROVIDER_RESULT, FinishReason::ProviderError, None)),
            Ok(answering(Some("Recovered answer."), FinishReason::Stop)),
        ],
        false,
    );
    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();

    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_durable_pair(&rig, PROVIDER_RESULT, trogonai_harness_types::ToolStatus::Success);
}
