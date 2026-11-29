use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use trogonai_harness_interaction::app_callbacks::AppCallbackHandler;
use trogonai_harness_output::tool_activity::ActivityProjection;
use trogonai_harness_types::{
    NoticeTone, ProviderUsage, ToolCallId, ToolName, ToolPresentationGroupId, ToolUsage, TurnPresentationOutcome,
};

use super::*;

#[derive(Default)]
struct App {
    events: Mutex<Vec<WorkerEvent>>,
    failures: AtomicUsize,
    cancelled: AtomicBool,
    prompts: Mutex<Vec<String>>,
    assistant: Mutex<String>,
    notices: Mutex<Vec<SemanticNotice>>,
}

impl App {
    fn snapshot() -> LifecycleSnapshot {
        LifecycleSnapshot {
            finalized_turn_watermark: None,
            active_tool_count: 0,
            focused_entry: None,
            focused_activity_kind: None,
            activity: ActivityProjection::None,
        }
    }
}

impl CallbackApplication for App {
    type Error = &'static str;

    fn command_output_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn push_worker_event(&self, event: WorkerEvent) -> Result<(), Self::Error> {
        self.events.lock().expect("events not poisoned").push(event);
        Ok(())
    }

    fn active_turn_id(&self) -> Option<TurnId> {
        Some(TurnId::new(7))
    }

    fn handle_delivery_error(&self, _error: Self::Error) {
        self.failures.fetch_add(1, Ordering::SeqCst);
    }

    fn lifecycle_snapshot(&self) -> LifecycleSnapshot {
        Self::snapshot()
    }

    fn lifecycle_record(&self, _id: &ToolLifecycleId) -> Option<ToolPresentationRecord> {
        None
    }

    fn apply_tool_lifecycle(&self, _event: ToolLifecycleEvent) -> Result<LifecycleTransition, Self::Error> {
        Ok(LifecycleTransition {
            previous_focused_entry: None,
            snapshot: Self::snapshot(),
            applied_activity_kind: None,
            terminal_record: None,
        })
    }

    fn finish_tool_lifecycle_batch(&self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn write_user_prompt(&self, prompt: UserTurn) -> Result<(), Self::Error> {
        self.prompts.lock().expect("prompts not poisoned").push(prompt.text);
        Ok(())
    }

    fn append_assistant_text(&self, text: &str) -> Result<(), Self::Error> {
        self.assistant.lock().expect("assistant not poisoned").push_str(text);
        Ok(())
    }

    fn drain_assistant_text(&self) -> Result<AssistantTextDrainResult, Self::Error> {
        Ok(AssistantTextDrainResult::Drained)
    }

    fn write_notice(&self, notice: SemanticNotice) -> Result<(), Self::Error> {
        self.notices.lock().expect("notices not poisoned").push(notice);
        Ok(())
    }

    fn write_command_output(
        &self,
        _lifecycle_id: Option<ToolLifecycleId>,
        _stream: Stream,
        _text: &str,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn finish_command_output(&self, _lifecycle_id: Option<ToolLifecycleId>) -> Result<(), Self::Error> {
        Ok(())
    }

    fn register_diff(&self, _diff: DiffEntryPayload) -> Result<(), Self::Error> {
        Ok(())
    }

    fn append_finished_prompt(&self, _finished: FinishedPrompt) -> Result<(), Self::Error> {
        Ok(())
    }

    fn allow_session_grant(&self, _grant: SessionGrant) -> Result<(), Self::Error> {
        Ok(())
    }
}

fn lifecycle_id() -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(7), ToolCallId::new("call").expect("a valid call id"))
}

#[test]
fn direct_callbacks_queue_owned_events_and_preserve_usage_semantics() {
    let app = App::default();
    let mut bindings = Bindings::new(&app);

    bindings.on_usage(ProviderUsage {
        input_tokens: Some(100),
        output_tokens: Some(20),
        ..ProviderUsage::default()
    });
    bindings.on_inner_tool_usage(
        "web_search",
        ToolUsage {
            input_tokens: 999,
            output_tokens: 888,
            web_search_requests: 3,
        },
    );
    bindings
        .on_command_output_chunk(Some(&lifecycle_id()), Stream::Stdout, "visible")
        .expect("the event queue accepts output");

    assert_eq!(
        bindings.usage(),
        CallbackUsage {
            input_tokens: 100,
            output_tokens: 20,
            web_search_requests: 3,
        }
    );
    assert!(matches!(
        app.events.lock().expect("events not poisoned").as_slice(),
        [WorkerEvent::CommandOutput(_)]
    ));
}

#[test]
fn source_text_is_not_presented_but_rendered_and_operational_text_are() {
    let app = App::default();
    let bindings = Bindings::new(&app);

    bindings
        .push_text(TextEmission::AssistantSource("source".to_owned()))
        .expect("source retention needs no surface");
    bindings
        .push_text(TextEmission::AssistantRendered("rendered".to_owned()))
        .expect("rendered text queues");
    bindings
        .push_text(TextEmission::Operational("operational".to_owned()))
        .expect("operational text queues");

    let events = app.events.lock().expect("events not poisoned");
    assert_eq!(events.len(), 2);
    assert!(matches!(
        &events[0],
        WorkerEvent::AssistantPresentation(event)
            if **event == PresentationEvent::Text("rendered".to_owned())
    ));
    assert!(matches!(
        &events[1],
        WorkerEvent::AssistantPresentation(event)
            if **event == PresentationEvent::Text("operational".to_owned())
    ));
}

#[test]
fn semantic_and_progress_sinks_use_the_same_ordered_worker_queue() {
    let app = App::default();
    let bindings = Bindings::new(&app);

    futures_executor::block_on(SemanticPresentationSink::thematic_rule(&bindings));
    futures_executor::block_on(TurnProgressSink::phase(
        &bindings,
        TurnPhaseUpdate {
            turn_id: TurnId::new(7),
            step_id: trogonai_harness_types::StepId::new(1),
            phase: trogonai_harness_types::TurnPhase::Running,
        },
    ));
    bindings
        .finalize_turn(TurnId::new(7), TurnPresentationOutcome::Completed)
        .expect("turn finalization queues");

    let events = app.events.lock().expect("events not poisoned");
    assert!(matches!(
        events.as_slice(),
        [
            WorkerEvent::AssistantPresentation(_),
            WorkerEvent::TurnPhaseUpdate(_),
            WorkerEvent::ToolLifecycle(_)
        ]
    ));
}

#[test]
fn worker_handler_forwards_prompt_text_notice_and_lifecycle_without_erasure() {
    let app = App::default();
    let mut bindings = Bindings::new(&app);

    WorkerEventHandler::write_user_prompt(&mut bindings, UserTurn::new("prompt")).expect("prompt forwards");
    WorkerEventHandler::append_text(&mut bindings, "assistant").expect("text forwards");
    WorkerEventHandler::semantic_notice(
        &mut bindings,
        SemanticNotice::new("system", NoticeTone::Neutral, "notice"),
    )
    .expect("notice forwards");
    WorkerEventHandler::apply_tool_lifecycle(
        &mut bindings,
        ToolLifecycleEvent::Provisional(trogonai_harness_types::ProvisionalTool {
            id: lifecycle_id(),
            presentation_group: Some(ToolPresentationGroupId::new(
                TurnId::new(7),
                trogonai_harness_types::StepId::new(1),
            )),
            tool_name: Some(ToolName::new("read_file").expect("a tool name")),
            activity_kind: trogonai_harness_types::ToolActivityKind::Read,
        }),
    )
    .expect("lifecycle forwards");

    assert_eq!(app.prompts.lock().expect("prompts not poisoned").as_slice(), ["prompt"]);
    assert_eq!(
        app.assistant.lock().expect("assistant not poisoned").as_str(),
        "assistant"
    );
    assert_eq!(app.notices.lock().expect("notices not poisoned")[0].body, "notice");
}

#[test]
fn cancellation_drops_command_output_before_queueing() {
    let app = App::default();
    app.cancelled.store(true, Ordering::SeqCst);
    let mut bindings = Bindings::new(&app);

    bindings
        .on_command_output_chunk(None, Stream::Stderr, "late")
        .expect("late output is deliberately ignored");

    assert!(app.events.lock().expect("events not poisoned").is_empty());
}
