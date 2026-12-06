use super::*;

const FINAL: &str = "Verified provider answer.";
const RESULT: &str = "provider evidence";

struct TerminalProvider {
    answers: Mutex<VecDeque<ProviderCompletion>>,
    requests: Mutex<Vec<ProviderRequest>>,
    stream_text: bool,
    streamed_override: Option<String>,
    cancel: Option<trogonai_harness_host::CancelToken>,
}

impl TerminalProvider {
    fn with(answers: Vec<ProviderCompletion>, stream_text: bool) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into()),
            requests: Mutex::default(),
            stream_text,
            streamed_override: None,
            cancel: None,
        })
    }
}

#[async_trait]
impl StreamProvider for TerminalProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let completion = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ProviderError::BadRequest("unexpected extra provider request".into()))?;
        if let Some(cancel) = &self.cancel {
            cancel.cancel();
        }
        let mut events = Vec::new();
        if self.stream_text
            && let Some(text) = self.streamed_override.as_ref().or(completion.content.as_ref())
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

fn terminal(content: Option<&str>) -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: vec![trogonai_harness_types::ToolCall::provider_executed(
            trogonai_harness_types::ToolCallId::new("provider-call").unwrap(),
            trogonai_harness_types::ToolName::new("peek_file").unwrap(),
            "{}".into(),
            RESULT.into(),
        )],
        ..answering(content, FinishReason::Stop)
    }
}

fn durable(rig: &Rig) -> trogonai_harness_types::history::AssistantHistoryTurn {
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .expect("terminal tool work must survive durable encoding");
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("the turn must contain the assistant answer and provider tool work");
    };
    *answer
}

fn assert_one_pair(answer: &trogonai_harness_types::history::AssistantHistoryTurn) {
    let calls: Vec<_> = answer
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_calls)
        .collect();
    let results: Vec<_> = answer
        .execution
        .tool_steps
        .iter()
        .flat_map(|step| &step.tool_results)
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(results.len(), 1);
    assert_eq!(calls[0].id.as_str(), "provider-call");
    assert_eq!(results[0].call.as_str(), "provider-call");
    assert_eq!(results[0].output, RESULT);
}

#[test]
fn terminal_provider_tool_answers_finish_without_spending_another_step() {
    for stream_text in [false, true] {
        let rig = Rig::new();
        let mut config = a_config();
        config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(1);
        let provider = TerminalProvider::with(vec![terminal(Some(FINAL))], stream_text);

        rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();

        assert_eq!(provider.requests.lock().unwrap().len(), 1);
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        let answer = durable(&rig);
        assert_eq!(answer.assistant, FINAL);
        assert_one_pair(&answer);
        assert!(answer.execution.tool_steps[0].assistant.is_none());
        let mut messages = Vec::new();
        trogonai_harness_session::append_history_messages(&mut messages, &[HistoryTurn::Assistant(Box::new(answer))]);
        assert_eq!(
            messages
                .iter()
                .filter_map(Message::content)
                .map(|text| text.matches(FINAL).count())
                .sum::<usize>(),
            1,
            "the final answer must not also become tool-round commentary"
        );
    }
}

#[test]
fn terminal_provider_replay_is_split_between_the_tool_round_and_final_answer() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(1);
    let mut job = a_named_job();
    job.provider = trogonai_harness_types::ProviderId::Gateway;
    let mut completion = terminal(Some(FINAL));
    completion.provider_state_json = Some(
        serde_json::json!([
            {"type":"reasoning", "text":"retained reasoning"},
            {"type":"tool-call", "toolCallId":"provider-call"},
            {"type":"text", "offset":0, "length":FINAL.len()}
        ])
        .to_string(),
    );
    let provider = TerminalProvider::with(vec![completion], true);

    rig.run(&config, &job, &Serving(provider)).unwrap();

    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let answer = durable(&rig);
    assert_one_pair(&answer);
    let step_parts: serde_json::Value = serde_json::from_str(
        &answer.execution.tool_steps[0]
            .provider_replay
            .as_ref()
            .unwrap()
            .parts_json,
    )
    .unwrap();
    assert_eq!(
        step_parts,
        serde_json::json!([
            {"type":"reasoning", "text":"retained reasoning"},
            {"type":"tool-call", "toolCallId":"provider-call"}
        ])
    );
    let final_parts: serde_json::Value =
        serde_json::from_str(&answer.provider_replay.as_ref().unwrap().parts_json).unwrap();
    assert_eq!(
        final_parts,
        serde_json::json!([{"type":"text", "offset":0, "length":FINAL.len()}])
    );
}

#[test]
fn terminal_provider_tools_still_obey_the_existing_stop_hook() {
    let mut hooks = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    hooks
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "verify the result once more".into(),
        }))
        .unwrap();
    let rig = Rig::hooked(hooks.freeze());
    let provider = TerminalProvider::with(
        vec![
            terminal(Some(FINAL)),
            answering(Some("Checked answer."), FinishReason::Stop),
        ],
        false,
    );

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();

    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert!(
        provider.requests.lock().unwrap()[1]
            .messages
            .iter()
            .any(|message| { message.content().is_some_and(|text| text.contains(FINAL)) })
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let answer = durable(&rig);
    assert_one_pair(&answer);
    assert!(answer.assistant.contains("Checked answer."));
    assert!(
        rig.closing.finished.lock().unwrap()[0]
            .presentation_text
            .as_deref()
            .unwrap_or(&answer.assistant)
            .contains("Checked answer.")
    );
}

#[test]
fn provider_tools_without_final_text_still_ask_for_a_followup_answer() {
    let rig = Rig::new();
    let provider = TerminalProvider::with(vec![terminal(None), answering(Some(FINAL), FinishReason::Stop)], false);

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .unwrap();

    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_one_pair(&durable(&rig));
}

#[test]
fn whitespace_only_provider_text_does_not_finish_the_turn_with_a_synthetic_answer() {
    for stream_text in [false, true] {
        let rig = Rig::new();
        let provider = TerminalProvider::with(
            vec![terminal(Some(" \n\t")), answering(Some(FINAL), FinishReason::Stop)],
            stream_text,
        );

        rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
            .unwrap();

        assert_eq!(provider.requests.lock().unwrap().len(), 2);
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        let answer = durable(&rig);
        assert_eq!(answer.assistant, FINAL);
        assert_one_pair(&answer);
    }
}

#[test]
fn nonblank_streamed_text_still_completes_when_terminal_content_is_whitespace() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(1);
    let mut provider = TerminalProvider::with(vec![terminal(Some(" \n\t"))], true);
    Arc::get_mut(&mut provider).unwrap().streamed_override = Some(FINAL.into());

    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();

    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let answer = durable(&rig);
    assert_eq!(answer.assistant, FINAL);
    assert_one_pair(&answer);
}

#[test]
fn a_stop_with_a_local_tool_call_is_still_invalid() {
    for mixed in [false, true] {
        let rig = Rig::new();
        let mut completion = terminal(Some(FINAL));
        if !mixed {
            completion.tool_calls.clear();
        }
        completion
            .tool_calls
            .push(crate::tool_batch::tests::call("local", "peek_file"));
        let provider = TerminalProvider::with(vec![completion], true);

        assert!(rig.run(&a_config(), &a_named_job(), &Serving(provider)).is_err());
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
        assert!(crate::step_dispatch::tests::endings(&rig.rows).is_empty());
    }
}

#[test]
fn cancellation_before_terminal_admission_does_not_become_success() {
    let rig = Rig::new();
    let config = a_config();
    let mut provider = TerminalProvider::with(vec![terminal(Some(FINAL))], false);
    Arc::get_mut(&mut provider).unwrap().cancel = Some(config.cancel.clone());

    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();

    assert_eq!(provider.requests.lock().unwrap().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Interrupted]);
}
