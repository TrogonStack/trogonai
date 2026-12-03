use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::failure::{FieldConflict, FieldCorrection};
use trogonai_harness_contracts::{HandlerError, HandlerName, Hook, Scope, StopHandler, StopInput};
use trogonai_harness_host::Tracer;
use trogonai_harness_tooling::{HookRuntime, HookRuntimeView};
use trogonai_harness_types::Message;

use super::*;
use crate::tool_batch::ToolResultAccounting;
use crate::tool_batch::tests::{Heard, Rows, batch_recording, call, markers, registry, rows};

/// Everything the person watching was handed.
#[derive(Default)]
struct Watching {
    emitted: Mutex<Vec<String>>,
}

impl Watching {
    fn shown(&self) -> Vec<String> {
        self.emitted.lock().expect("no panic held the text").clone()
    }
}

#[async_trait(?Send)]
impl TextEmitter for Watching {
    async fn push_text(&self, emission: TextEmission) {
        self.emitted
            .lock()
            .expect("no panic held the text")
            .push(emission.text().to_owned());
    }
}

/// A `Stop` handler with one answer in it.
struct Scripted {
    name: HandlerName,
    answer: Mutex<Option<StopAction>>,
    seen: Mutex<Vec<String>>,
    cancel_on_entry: Option<CancelToken>,
}

impl Scripted {
    fn answering(answer: StopAction) -> Arc<Self> {
        Arc::new(Self {
            name: HandlerName::new("scripted").expect("a usable handler name"),
            answer: Mutex::new(Some(answer)),
            seen: Mutex::new(Vec::new()),
            cancel_on_entry: None,
        })
    }

    fn cancelling(cancel: &CancelToken) -> Arc<Self> {
        Arc::new(Self {
            name: HandlerName::new("scripted").expect("a usable handler name"),
            answer: Mutex::new(Some(StopAction::Allow)),
            seen: Mutex::new(Vec::new()),
            cancel_on_entry: Some(cancel.clone()),
        })
    }

    fn asked(&self) -> Vec<String> {
        self.seen.lock().expect("an unpoisoned log").clone()
    }
}

impl Hook for Scripted {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl StopHandler for Scripted {
    async fn run(&self, input: StopInput) -> Result<StopAction, HandlerError> {
        self.seen
            .lock()
            .expect("an unpoisoned log")
            .push(input.assistant_text.clone());
        if let Some(cancel) = &self.cancel_on_entry {
            cancel.cancel();
            return Err(HandlerError::Cancelled);
        }
        Ok(self
            .answer
            .lock()
            .expect("an unpoisoned script")
            .take()
            .expect("the handler is consulted once per test"))
    }
}

fn no_stop() -> HookRuntimeView {
    HookRuntime::new(Arc::new(Tracer::disabled())).freeze()
}

fn stopping(handler: Arc<Scripted>) -> HookRuntimeView {
    let mut runtime = HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime.register_stop(handler).expect("a free handler name");
    runtime.freeze()
}

fn correction(action: &str) -> String {
    FieldCorrection {
        action: action.to_owned(),
        invalid_fields: vec!["session_id".to_owned()],
        missing_fields: Vec::new(),
        allowed_fields: vec!["action".to_owned(), "command".to_owned()],
        conflicts: Vec::<FieldConflict>::new(),
    }
    .to_json()
}

/// A retry state that has just seen the same correction twice running.
fn repeated() -> TerminalValidationRetryState {
    let terminal = call("terminal-call", "terminal");
    let body = correction("start");
    let mut state = TerminalValidationRetryState::new();
    state.begin_batch();
    state.observe(&terminal, &body);
    assert_eq!(state.finish_batch(), None, "one batch repeats nothing");
    state.begin_batch();
    state.observe(&terminal, &body);
    state
}

/// Settles a step the provider had nothing more to send after.
fn settled(
    view: &HookRuntimeView,
    cancel: &CancelToken,
    watching: &Watching,
    stop_state: &mut CommonStopState,
    suffix: &mut TurnSuffix<'_>,
    completion: TerminalCompletion<'_>,
) -> StepEnding {
    let scope = Scope::interactive("/workspace");
    let lifecycle = LifecycleContext::new(view, &scope);
    let sink = Rows::default();
    let registry = registry();
    let styles = markers();
    let context = rows(&sink, &registry, &styles);
    let heard = Heard::default();
    let recording = batch_recording(&context, &heard);
    block_on(settle_terminal_completion(
        CompletionSeams {
            lifecycle: &lifecycle,
            cancel,
            recording: &recording,
            text: watching,
            contract: None,
            finish_review: None,
            project_notes: None,
        },
        stop_state,
        suffix,
        TurnId::new(7),
        completion,
    ))
}

fn said(text: &str) -> TerminalCompletion<'_> {
    TerminalCompletion {
        raw_text: text,
        content: text,
        provider_replay: None,
        disposition: Disposition::Completed,
        can_continue: true,
        stands_in_for_silence: true,
        step: StepId::new(2),
    }
}

#[test]
fn what_a_person_said_while_approving_reaches_the_model_with_the_results() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    batch.append_permission_feedback(&call("c1", "read_file").id, &["go ahead"]);

    close_step_suffix(&mut suffix, &mut batch, ReviewContinuation::NotRequested, None)
        .expect("no image ids to disagree about");

    assert_eq!(
        suffix
            .messages()
            .iter()
            .filter_map(Message::content)
            .collect::<Vec<_>>(),
        vec!["go ahead"]
    );
    assert!(
        batch.pending_feedback().is_empty(),
        "what has been handed over is not still waiting to be"
    );
}

#[test]
fn the_images_a_step_looked_at_stop_being_owed_a_look() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut pending_ids = vec![1, 2, 3];

    close_step_suffix(
        &mut suffix,
        &mut batch,
        ReviewContinuation::NotRequested,
        Some(SettledImages {
            pending_ids: &mut pending_ids,
            settled_ids: vec![2],
        }),
    )
    .expect("distinct catalog ids");

    assert_eq!(pending_ids, vec![1, 3]);
}

#[test]
fn a_step_that_settled_no_images_leaves_what_is_owed_alone() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut pending_ids = vec![1, 2];

    close_step_suffix(
        &mut suffix,
        &mut batch,
        ReviewContinuation::NotRequested,
        Some(SettledImages {
            pending_ids: &mut pending_ids,
            settled_ids: Vec::new(),
        }),
    )
    .expect("distinct catalog ids");

    assert_eq!(pending_ids, vec![1, 2]);
}

#[test]
fn a_step_that_settled_the_same_image_twice_is_not_a_step_that_settled_it() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut pending_ids = vec![1, 2];

    let refused = close_step_suffix(
        &mut suffix,
        &mut batch,
        ReviewContinuation::NotRequested,
        Some(SettledImages {
            pending_ids: &mut pending_ids,
            settled_ids: vec![1, 1],
        }),
    );

    assert!(refused.is_err());
}

#[test]
fn a_step_that_changed_a_file_is_asked_to_read_it_back_last() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let changed = call("c1", "write_file");
    suffix.append_tool_result(
        &mut batch,
        &changed,
        "done",
        None,
        ToolResultAccounting {
            marks_write: true,
            ..ToolResultAccounting::default()
        },
        None,
    );
    batch.append_permission_feedback(&changed.id, &["go ahead"]);

    close_step_suffix(&mut suffix, &mut batch, ReviewContinuation::Requested, None)
        .expect("no image ids to disagree about");

    let last = suffix.messages().last().and_then(Message::content);
    assert_ne!(last, Some("go ahead"));
    assert!(
        last.is_some_and(|text| !text.is_empty()),
        "a step that wrote something is asked to read it back after everything else"
    );
}

#[test]
fn a_batch_that_repeated_nothing_lets_the_turn_go_on() {
    let heard = Heard::default();
    let mut retry = TerminalValidationRetryState::new();
    retry.begin_batch();
    let mut stop_state = CommonStopState::default();

    let ending = block_on(stop_for_repeated_validation(&mut retry, &heard, &mut stop_state));

    assert!(ending.is_none());
    assert!(heard.said().is_empty());
    assert!(!stop_state.terminal_materializing);
}

#[test]
fn the_same_invalid_terminal_call_twice_ends_the_turn_and_says_why() {
    let heard = Heard::default();
    let mut retry = repeated();
    let mut stop_state = CommonStopState::default();

    let ending = block_on(stop_for_repeated_validation(&mut retry, &heard, &mut stop_state))
        .expect("a repeated correction ends the turn");

    assert_eq!(ending.outcome, PromptOutcome::TerminalValidationRetry);
    assert_eq!(heard.said(), vec![REPEATED_TERMINAL_VALIDATION_NOTICE]);
    assert!(stop_state.terminal_materializing);
}

#[test]
fn an_ending_forced_before_anything_was_contributed_has_nothing_to_end_on() {
    let heard = Heard::default();
    let mut retry = repeated();
    let mut stop_state = CommonStopState {
        latest_partial: Some("half an answer".to_owned()),
        ..CommonStopState::default()
    };

    let ending = block_on(stop_for_repeated_validation(&mut retry, &heard, &mut stop_state))
        .expect("a repeated correction ends the turn");

    assert_eq!(
        ending.assistant_text, "",
        "a handler that contributed nothing leaves nothing to end on"
    );
}

#[test]
fn an_ending_forced_after_a_handler_spoke_ends_on_everything_said_so_far() {
    let heard = Heard::default();
    let mut retry = repeated();
    let mut stop_state = CommonStopState {
        retained_candidate: Some("keep going".to_owned()),
        latest_partial: Some("half an answer".to_owned()),
        ..CommonStopState::default()
    };

    let ending = block_on(stop_for_repeated_validation(&mut retry, &heard, &mut stop_state))
        .expect("a repeated correction ends the turn");

    assert_eq!(ending.assistant_text, "keep going\nhalf an answer");
}

#[test]
fn a_turn_with_nobody_left_to_ask_ends_on_what_the_model_said() {
    let watching = Watching::default();
    let mut stop_state = CommonStopState::default();
    let mut suffix = TurnSuffix::new();

    let ending = settled(
        &no_stop(),
        &CancelToken::new(),
        &watching,
        &mut stop_state,
        &mut suffix,
        said("the answer"),
    );

    assert_eq!(
        ending,
        StepEnding::Finish(Box::new(AssistantEnding {
            assistant_text: "the answer".to_owned(),
            outcome: PromptOutcome::Assistant,
        }))
    );
    assert_eq!(watching.shown(), vec!["\n"]);
}

#[test]
fn a_model_that_wrote_nothing_is_recorded_as_having_finished() {
    let watching = Watching::default();
    let mut stop_state = CommonStopState::default();
    let mut suffix = TurnSuffix::new();

    let ending = settled(
        &no_stop(),
        &CancelToken::new(),
        &watching,
        &mut stop_state,
        &mut suffix,
        said("   "),
    );

    assert_eq!(
        ending,
        StepEnding::Finish(Box::new(AssistantEnding {
            assistant_text: NOTHING_WRITTEN.to_owned(),
            outcome: PromptOutcome::Assistant,
        }))
    );
    assert_eq!(
        watching.shown(),
        vec![NOTHING_WRITTEN, "\n"],
        "a person watching is told the turn is done rather than left with a blank"
    );
}

#[test]
fn a_handler_that_has_already_answered_this_turn_is_not_asked_again() {
    let handler = Scripted::answering(StopAction::Allow);
    let view = stopping(handler.clone());
    let watching = Watching::default();
    let mut stop_state = CommonStopState {
        dispatched: true,
        ..CommonStopState::default()
    };
    let mut suffix = TurnSuffix::new();

    let ending = settled(
        &view,
        &CancelToken::new(),
        &watching,
        &mut stop_state,
        &mut suffix,
        said("the answer"),
    );

    assert!(matches!(ending, StepEnding::Finish(_)));
    assert!(handler.asked().is_empty());
}

#[test]
fn a_handler_that_lets_the_turn_end_is_shown_the_answer_a_person_would_read() {
    let handler = Scripted::answering(StopAction::Allow);
    let view = stopping(handler.clone());
    let watching = Watching::default();
    let mut stop_state = CommonStopState::default();
    let mut suffix = TurnSuffix::new();

    let ending = settled(
        &view,
        &CancelToken::new(),
        &watching,
        &mut stop_state,
        &mut suffix,
        said("**bold** answer"),
    );

    assert_eq!(handler.asked(), vec!["bold answer"]);
    assert_eq!(
        ending,
        StepEnding::Finish(Box::new(AssistantEnding {
            assistant_text: "bold answer".to_owned(),
            outcome: PromptOutcome::Assistant,
        }))
    );
    assert!(stop_state.terminal_materializing);
}

#[test]
fn an_answer_holding_a_fenced_block_keeps_its_fences_when_a_handler_is_asked() {
    let handler = Scripted::answering(StopAction::Allow);
    let view = stopping(handler);
    let watching = Watching::default();
    let mut stop_state = CommonStopState::default();
    let mut suffix = TurnSuffix::new();

    let fenced = "here it is\n```\nlet x = 1;\n```";
    settled(
        &view,
        &CancelToken::new(),
        &watching,
        &mut stop_state,
        &mut suffix,
        said(fenced),
    );

    assert_eq!(stop_state.retained_candidate.as_deref(), Some(fenced));
}

#[test]
fn replay_spans_keep_raw_history_while_the_stop_handler_receives_display_text() {
    let source = " **Answer.** ";
    let replay = trogonai_harness_types::ProviderReplay {
        source: trogonai_harness_types::ProviderSelection {
            provider: trogonai_harness_types::ProviderId::Codex,
            model: trogonai_harness_types::ModelId::new("rust-fixture-model").unwrap(),
        },
        parts_json: serde_json::json!([{
            "type":"message", "phase":"final_answer", "offset":0, "length":source.len()
        }])
        .to_string(),
    };
    let handler = Scripted::answering(StopAction::Allow);
    let view = stopping(handler.clone());
    let watching = Watching::default();
    let mut stop_state = CommonStopState::default();
    let mut suffix = TurnSuffix::new();
    let mut completion = said(source);
    completion.provider_replay = Some(&replay);
    let ending = settled(
        &view,
        &CancelToken::new(),
        &watching,
        &mut stop_state,
        &mut suffix,
        completion,
    );
    assert_eq!(handler.asked(), ["Answer."]);
    assert_eq!(
        ending,
        StepEnding::Finish(Box::new(AssistantEnding {
            assistant_text: source.into(),
            outcome: PromptOutcome::Assistant,
        }))
    );
}

#[test]
fn a_handler_that_asks_for_one_more_step_gets_one_in_its_own_words() {
    let handler = Scripted::answering(StopAction::ContinueOnce {
        context: "check the tests".to_owned(),
    });
    let view = stopping(handler);
    let watching = Watching::default();
    let mut stop_state = CommonStopState::default();
    let mut suffix = TurnSuffix::new();

    let ending = settled(
        &view,
        &CancelToken::new(),
        &watching,
        &mut stop_state,
        &mut suffix,
        said("the answer"),
    );

    assert_eq!(ending, StepEnding::NextStep);
    let carried: Vec<&str> = suffix.messages().iter().filter_map(Message::content).collect();
    assert_eq!(carried.len(), 2);
    assert_eq!(carried[0], "the answer");
    assert!(carried[1].contains("check the tests"));
    assert!(stop_state.dispatched);
    assert!(!stop_state.terminal_materializing);
}

#[test]
fn a_turn_stopped_while_the_handler_was_deciding_ends_nowhere() {
    let cancel = CancelToken::new();
    let view = stopping(Scripted::cancelling(&cancel));
    let watching = Watching::default();
    let mut stop_state = CommonStopState::default();
    let mut suffix = TurnSuffix::new();

    let ending = settled(
        &view,
        &cancel,
        &watching,
        &mut stop_state,
        &mut suffix,
        said("the answer"),
    );

    assert_eq!(ending, StepEnding::Stopped);
    assert!(
        suffix.messages().is_empty(),
        "a turn that stopped has nothing to carry into a step it will not take"
    );
    assert_eq!(
        stop_state.retained_candidate.as_deref(),
        Some("the answer"),
        "what the handler was being asked about is what an interrupted turn keeps"
    );
}

#[test]
fn the_person_watching_gets_one_break_after_the_answer_however_it_ends() {
    for action in [
        StopAction::Allow,
        StopAction::ContinueOnce {
            context: "again".to_owned(),
        },
    ] {
        let view = stopping(Scripted::answering(action));
        let watching = Watching::default();
        let mut stop_state = CommonStopState::default();
        let mut suffix = TurnSuffix::new();

        settled(
            &view,
            &CancelToken::new(),
            &watching,
            &mut stop_state,
            &mut suffix,
            said("the answer"),
        );

        assert_eq!(watching.shown(), vec!["\n"]);
    }
}
