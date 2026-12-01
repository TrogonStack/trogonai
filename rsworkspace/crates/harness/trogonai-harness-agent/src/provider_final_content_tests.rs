use super::*;

struct ScriptedEvents {
    steps: Mutex<VecDeque<Vec<StreamEvent>>>,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for ScriptedEvents {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().unwrap().push(request);
        let events = self.steps.lock().unwrap().pop_front().expect("a scripted step");
        Ok(Box::pin(futures_util::stream::iter(events.into_iter().map(Ok))))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn provider(steps: Vec<Vec<StreamEvent>>) -> Arc<ScriptedEvents> {
    Arc::new(ScriptedEvents {
        steps: Mutex::new(steps.into()),
        requests: Mutex::default(),
    })
}

fn rendered(rig: &Rig) -> String {
    rig.said
        .emitted
        .lock()
        .unwrap()
        .iter()
        .filter_map(|emission| match emission {
            TextEmission::AssistantRendered(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_finished_only_provider_answer_reaches_the_user_and_history() {
    let rig = Rig::new();
    let serving = provider(vec![vec![StreamEvent::Finished(Box::new(answering(
        Some("FINAL_ONLY_VISIBLE"),
        FinishReason::Stop,
    )))]]);
    rig.run(&a_config(), &a_named_job(), &Serving(serving.clone())).unwrap();
    assert_eq!(rendered(&rig).matches("FINAL_ONLY_VISIBLE").count(), 1);
    assert_eq!(serving.requests.lock().unwrap().len(), 1);
    let finished = rig.closing.finished.lock().unwrap();
    let HistoryTurn::Assistant(answer) = &finished[0].turn else {
        panic!("an assistant answer")
    };
    assert_eq!(answer.assistant, "FINAL_ONLY_VISIBLE");
}

#[test]
fn streamed_chunks_and_their_final_summary_are_presented_once() {
    let rig = Rig::new();
    let serving = provider(vec![vec![
        StreamEvent::Content("STREAMED_".into()),
        StreamEvent::Content("VISIBLE".into()),
        StreamEvent::Finished(Box::new(answering(Some("STREAMED_VISIBLE"), FinishReason::Stop))),
    ]]);
    rig.run(&a_config(), &a_named_job(), &Serving(serving.clone())).unwrap();
    assert_eq!(rendered(&rig).matches("STREAMED_VISIBLE").count(), 1);
    assert_eq!(serving.requests.lock().unwrap().len(), 1);
}

#[test]
fn finished_only_tools_continue_without_inventing_assistant_text() {
    let rig = Rig::new();
    let call = crate::tool_batch::tests::call("final-only-tool", "peek_file");
    let serving = provider(vec![
        vec![StreamEvent::Finished(Box::new(ProviderCompletion {
            tool_calls: vec![call],
            ..answering(None, FinishReason::ToolCalls)
        }))],
        vec![StreamEvent::Finished(Box::new(answering(
            Some("AFTER_TOOL_VISIBLE"),
            FinishReason::Stop,
        )))],
    ]);
    rig.run(&a_config(), &a_named_job(), &Serving(serving.clone())).unwrap();
    assert_eq!(rendered(&rig).matches("AFTER_TOOL_VISIBLE").count(), 1);
    assert!(!rendered(&rig).contains("Done."));
    let requests = serving.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].messages.iter().any(|message| matches!(message,
        Message::ToolResult { tool_call_id, .. } if tool_call_id.as_str() == "final-only-tool"
    )));
}
