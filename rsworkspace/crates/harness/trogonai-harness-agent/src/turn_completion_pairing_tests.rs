use super::*;

struct ScriptedEvents {
    turns: Mutex<VecDeque<Vec<Result<StreamEvent, ProviderError>>>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

impl ScriptedEvents {
    fn with(turns: Vec<Vec<Result<StreamEvent, ProviderError>>>) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(turns.into()),
            requests: Mutex::default(),
        })
    }

    fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

#[async_trait]
impl StreamProvider for ScriptedEvents {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let events = self
            .turns
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| ProviderError::BadRequest("unexpected additional step".into()))?;
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn provider_call() -> trogonai_harness_types::ToolCall {
    trogonai_harness_types::ToolCall::provider_executed(
        trogonai_harness_types::ToolCallId::new("provider-call").unwrap(),
        trogonai_harness_types::ToolName::new("peek_file").unwrap(),
        "{}".into(),
        "provider retained result".into(),
    )
}

fn terminal(content: Option<&str>, repeated_call: bool) -> Vec<Result<StreamEvent, ProviderError>> {
    vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: repeated_call.then(provider_call).into_iter().collect(),
        ..answering(
            content,
            if repeated_call {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            },
        )
    })))]
}

fn recorded_provider_failure() -> Vec<Result<StreamEvent, ProviderError>> {
    vec![Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
        tool_calls: vec![provider_call()],
        ..answering(None, FinishReason::ProviderError)
    })))]
}

fn assert_committed_once(rig: &Rig, final_answer: &str) {
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed], "{}", rig.traced());
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .expect("completed history must survive durable encoding");
    let HistoryTurn::Assistant(answer) = restored else {
        panic!("the turn must retain its assistant answer");
    };
    assert_eq!(answer.assistant, final_answer);
    assert_eq!(answer.execution.tool_steps.len(), 1, "{answer:?}\n{}", rig.traced());
    let tool_step = &answer.execution.tool_steps[0];
    assert_eq!(tool_step.tool_calls.len(), 1);
    assert_eq!(tool_step.tool_results.len(), 1);
    assert_eq!(tool_step.tool_results[0].call.as_str(), "provider-call");
    assert_eq!(tool_step.tool_results[0].output, "provider retained result");
}

#[test]
fn terminal_only_text_survives_suppression_of_an_already_recorded_provider_call() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(2);
    let job = a_named_job();
    let provider = ScriptedEvents::with(vec![
        recorded_provider_failure(),
        terminal(Some("Verified provider result."), true),
    ]);

    rig.run(&config, &job, &Serving(provider.clone()))
        .expect("a terminal-only answer must finish within the current step budget");

    assert_eq!(provider.request_count(), 2);
    assert_committed_once(&rig, "Verified provider result.");
}

#[test]
fn a_repeated_provider_call_without_new_text_still_requires_an_answer() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(3);
    let provider = ScriptedEvents::with(vec![
        recorded_provider_failure(),
        terminal(Some(" \n\t"), true),
        terminal(Some("Now answered."), false),
    ]);

    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();

    assert_eq!(provider.request_count(), 3);
    assert_committed_once(&rig, "Now answered.");
}

#[test]
fn streamed_text_still_takes_precedence_over_terminal_content_after_call_suppression() {
    let rig = Rig::new();
    let mut config = a_config();
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(2);
    let mut repeated = terminal(Some("different terminal text"), true);
    repeated.insert(0, Ok(StreamEvent::Content("Streamed answer.".into())));
    let provider = ScriptedEvents::with(vec![recorded_provider_failure(), repeated]);

    rig.run(&config, &a_named_job(), &Serving(provider.clone())).unwrap();

    assert_eq!(provider.request_count(), 2);
    assert_committed_once(&rig, "Streamed answer.");
}
