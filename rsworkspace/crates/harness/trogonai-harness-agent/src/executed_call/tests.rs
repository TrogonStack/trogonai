use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::{TraceContext, Tracer};
use trogonai_harness_text::diff::DiffEntryPayload;
use trogonai_harness_types::notice::{NoticeTone, SemanticNotice};
use trogonai_harness_types::{
    Message, ToolImage, ToolLifecycleEvent, ToolOutputFragment, ToolResultMemory, ToolStructuredContent,
};

use super::*;
use crate::runtime_deps::TextEmission;
use crate::tool_batch::tests::{
    Heard, Publisher, Rows, batch_recording, call, committed_handoff, markers, preparation, registry, rows,
};
use crate::tool_contracts::{SecondaryPublicationReport, SecondarySinkOutcome};

/// Everything a person was shown of a call that ran.
#[derive(Default)]
struct Shown {
    text: Mutex<Vec<String>>,
    diffs: Mutex<Vec<String>>,
    notices: Mutex<Vec<String>>,
    feedback: Mutex<Vec<String>>,
    commands: Mutex<Vec<String>>,
}

#[async_trait(?Send)]
impl TextEmitter for Shown {
    async fn push_text(&self, emission: TextEmission) {
        self.text
            .lock()
            .expect("no panic held the text")
            .push(emission.text().to_owned());
    }
}

#[async_trait(?Send)]
impl DiffBlockSink for Shown {
    async fn push_diff_block(&self, entry: &DiffEntryPayload) {
        self.diffs
            .lock()
            .expect("no panic held the changes")
            .push(format!("+{} -{}", entry.additions, entry.deletions));
    }
}

#[async_trait(?Send)]
impl InteractiveNoticeSink for Shown {
    async fn push_interactive(&self, notice: &SemanticNotice) {
        self.notices
            .lock()
            .expect("no panic held the notices")
            .push(notice.body.clone());
    }
}

#[async_trait(?Send)]
impl PermissionFeedbackPublisher for Shown {
    async fn push_user_feedback(&self, text: &str) {
        self.feedback
            .lock()
            .expect("no panic held what was said")
            .push(text.to_owned());
    }
}

#[async_trait(?Send)]
impl CommandOutputSink for Shown {
    async fn complete(&self, lifecycle: ToolLifecycleId) -> Result<(), LifecycleDeliveryFailedError> {
        self.commands
            .lock()
            .expect("no panic held the commands")
            .push(lifecycle.call.as_str().to_owned());
        Ok(())
    }
}

static TRACER: std::sync::LazyLock<Tracer> = std::sync::LazyLock::new(Tracer::disabled);

/// What one settling left behind.
#[derive(Debug)]
struct Wrote {
    settlement: ExecutedSettlement,
    batch: StepBatch,
    suffix: TurnSuffix<'static>,
}

/// Settles one call that ran, however the test set it up.
fn wrote(
    sink: &Rows,
    heard: &Heard,
    shown: &Shown,
    watching: bool,
    feedback: ExecutedFeedback<'_>,
    mut execution: ToolExecutionResult,
) -> Result<Wrote, ExecutedCallFailedError> {
    let registry = registry();
    let styles = markers();
    let context = rows(sink, &registry, &styles);
    let recording = batch_recording(&context, heard);
    let publisher = Publisher(SecondaryPublicationReport {
        diff: SecondarySinkOutcome::Published,
        tracker: SecondarySinkOutcome::Published,
    });
    let committed = CommittedFileRecording {
        rows: &context,
        notices: heard,
        publisher: &publisher,
        deferred: None,
        tracer: &TRACER,
        trace_context: TraceContext::default(),
        language: None,
    };
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut identical_failure_escalation = crate::tool_admission::IdenticalFailureEscalationState::default();
    let held = call("r-call", "terminal");
    let settlement = block_on(settle_executed_call(
        ExecutedStepSeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            output: preparation(),
            capability: None,
            committed: &committed,
            identical_failure_escalation: &mut identical_failure_escalation,
        },
        &ExecutedSurfaces {
            text: shown,
            diffs: Some(shown),
            commands: watching.then_some(shown as &dyn CommandOutputSink),
            interactive: Some(shown),
            feedback: shown,
        },
        ExecutedCall {
            call: &held,
            row_call: &held,
            start: AuthoritativeStart::Published,
            file_display_path: None,
            lifecycle: watching.then(|| ToolLifecycleId::new(context.turn, held.id.clone())),
        },
        feedback,
        None,
        &mut execution,
    ))?;
    Ok(Wrote {
        settlement,
        batch,
        suffix,
    })
}

/// Settles one call with no surface taking notices for the person watching.
fn unwatched(
    heard: &Heard,
    shown: &Shown,
    mut execution: ToolExecutionResult,
) -> Result<ExecutedSettlement, ExecutedCallFailedError> {
    let sink = Rows::default();
    let registry = registry();
    let styles = markers();
    let context = rows(&sink, &registry, &styles);
    let recording = batch_recording(&context, heard);
    let publisher = Publisher(SecondaryPublicationReport {
        diff: SecondarySinkOutcome::Published,
        tracker: SecondarySinkOutcome::Published,
    });
    let committed = CommittedFileRecording {
        rows: &context,
        notices: heard,
        publisher: &publisher,
        deferred: None,
        tracer: &TRACER,
        trace_context: TraceContext::default(),
        language: None,
    };
    let mut statuses = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut identical_failure_escalation = crate::tool_admission::IdenticalFailureEscalationState::default();
    let held = call("r-call", "terminal");
    block_on(settle_executed_call(
        ExecutedStepSeams {
            statuses: &mut statuses,
            suffix: &mut suffix,
            batch: &mut batch,
            recording: &recording,
            output: preparation(),
            capability: None,
            committed: &committed,
            identical_failure_escalation: &mut identical_failure_escalation,
        },
        &ExecutedSurfaces {
            text: shown,
            diffs: None,
            commands: None,
            interactive: None,
            feedback: shown,
        },
        ExecutedCall {
            call: &held,
            row_call: &held,
            start: AuthoritativeStart::Published,
            file_display_path: None,
            lifecycle: None,
        },
        ExecutedFeedback::default(),
        None,
        &mut execution,
    ))
}

fn a_notice() -> SemanticNotice {
    SemanticNotice::new("terminal", NoticeTone::Warning, "watch out")
}

fn closed(sink: &Rows) -> Vec<String> {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.id.call.as_str().to_owned()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_call_that_did_what_it_was_asked_is_one_result_and_no_error() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();

    let wrote = wrote(
        &sink,
        &heard,
        &shown,
        false,
        ExecutedFeedback::default(),
        ToolExecutionResult::success("done"),
    )
    .expect("a call that owns its own result");

    assert_eq!(wrote.settlement, ExecutedSettlement::Continue);
    assert_eq!(wrote.suffix.messages().len(), 1);
    assert_eq!(wrote.batch.total_count(), 1);
    assert_eq!(wrote.batch.error_count(), 0);
    assert_eq!(closed(&sink), ["r-call".to_owned()]);
}

#[test]
fn images_a_call_produced_reach_the_model_facing_result() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        images: vec![ToolImage {
            data: "iVBORw0KGgo=".to_owned(),
            mime_type: "image/png".to_owned(),
        }],
        output_fragments: vec![ToolOutputFragment::Json(
            ToolStructuredContent::parse(r#"{"kind":"preview"}"#).expect("a JSON value"),
        )],
        ..ToolExecutionResult::success("look")
    };

    let wrote = wrote(&sink, &heard, &shown, false, ExecutedFeedback::default(), execution)
        .expect("a call that owns its own result");

    let Message::ToolResult {
        memory: Some(memory), ..
    } = &wrote.suffix.messages()[0]
    else {
        panic!("the call produced a remembered tool result");
    };
    assert_eq!(
        memory.images(),
        [ToolImage {
            data: "iVBORw0KGgo=".to_owned(),
            mime_type: "image/png".to_owned(),
        }]
    );
    assert!(matches!(
        &memory.output_fragments()[0],
        ToolOutputFragment::Json(value) if value.value()["kind"] == "preview"
    ));
}

#[test]
fn a_call_that_did_not_counts_against_the_step() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();

    let wrote = wrote(
        &sink,
        &heard,
        &shown,
        false,
        ExecutedFeedback::default(),
        ToolExecutionResult::failure("no such file"),
    )
    .expect("a call that owns its own result");

    assert_eq!(wrote.batch.total_count(), 1);
    assert_eq!(wrote.batch.error_count(), 1);
}

#[test]
fn a_step_that_watches_calls_hears_how_this_one_ended() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();

    wrote(
        &sink,
        &heard,
        &shown,
        false,
        ExecutedFeedback::default(),
        ToolExecutionResult::failure("no such file"),
    )
    .expect("a call that owns its own result");

    assert_eq!(
        heard.activity.lock().expect("no panic held them").clone(),
        [("r-call".to_owned(), ToolActivityPhase::Failed)]
    );
}

#[test]
fn a_result_prepared_for_a_change_this_call_never_made_belongs_elsewhere() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        prepared_result_memory: Some(ToolResultMemory::inline(4, 4, false)),
        ..ToolExecutionResult::success("done")
    };

    let failed = wrote(&sink, &heard, &shown, false, ExecutedFeedback::default(), execution)
        .expect_err("a result that says it belongs to another call");

    assert!(matches!(failed, ExecutedCallFailedError::BelongsElsewhere));
}

#[test]
fn a_change_committed_before_the_call_returned_is_written_down_by_its_own_path() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        committed_file_handoff: Some(Box::new(committed_handoff())),
        prepared_result_memory: Some(ToolResultMemory::inline(17, 17, false)),
        ..ToolExecutionResult::success("wrote src/main.rs")
    };

    let wrote = wrote(
        &sink,
        &heard,
        &shown,
        false,
        ExecutedFeedback {
            permission: Some("go ahead"),
            widening: None,
        },
        execution,
    )
    .expect("a call whose change was committed");

    assert_eq!(wrote.settlement, ExecutedSettlement::Continue);
    assert_eq!(
        shown.feedback.lock().expect("no panic held them").clone(),
        ["go ahead".to_owned()]
    );
}

#[test]
fn a_call_that_ends_the_turn_hands_the_ending_to_whoever_asked() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        finish_turn: true,
        ..ToolExecutionResult::success("all done")
    };

    let wrote = wrote(
        &sink,
        &heard,
        &shown,
        false,
        ExecutedFeedback {
            permission: Some("go ahead"),
            widening: Some("wider is fine"),
        },
        execution,
    )
    .expect("a call that owns its own result");

    assert_eq!(wrote.settlement, ExecutedSettlement::FinishTurn("all done".to_owned()));
    assert_eq!(
        shown.feedback.lock().expect("no panic held them").clone(),
        ["go ahead".to_owned(), "wider is fine".to_owned()],
        "what was said arrives in the order it was said"
    );
    assert!(
        wrote.batch.pending_feedback().is_empty(),
        "an ending carries what was said rather than leaving it for a next step"
    );
}

#[test]
fn a_change_goes_to_the_surface_that_draws_changes() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        diff_entry: Some(DiffEntryPayload {
            preview: Vec::new(),
            additions: 3,
            deletions: 1,
            full: None,
        }),
        ..ToolExecutionResult::success("done")
    };

    wrote(&sink, &heard, &shown, false, ExecutedFeedback::default(), execution)
        .expect("a call that owns its own result");

    assert_eq!(
        shown.diffs.lock().expect("no panic held them").clone(),
        ["+3 -1".to_owned()]
    );
    assert!(
        shown.text.lock().expect("no panic held it").is_empty(),
        "a change reaches the change surface and nothing else"
    );
}

#[test]
fn a_notice_for_the_person_watching_reaches_a_surface_that_takes_one() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        interactive_notice: Some(a_notice()),
        ..ToolExecutionResult::success("done")
    };

    wrote(&sink, &heard, &shown, false, ExecutedFeedback::default(), execution)
        .expect("a call that owns its own result");

    assert_eq!(
        shown.notices.lock().expect("no panic held them").clone(),
        ["watch out".to_owned()]
    );
}

#[test]
fn a_notice_for_nobody_watching_is_said_plainly_instead() {
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        interactive_notice: Some(a_notice()),
        ..ToolExecutionResult::success("done")
    };

    unwatched(&heard, &shown, execution).expect("a call that owns its own result");

    assert!(
        shown.notices.lock().expect("no panic held them").is_empty(),
        "no surface took it"
    );
    assert!(heard.said().contains(&"watch out".to_owned()));
}

#[test]
fn a_turn_ending_with_nobody_watching_says_the_sessions_own_notice() {
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        finish_turn: true,
        interactive_notice: Some(a_notice()),
        system_notice: Some("the session is over".to_owned()),
        ..ToolExecutionResult::success("all done")
    };

    unwatched(&heard, &shown, execution).expect("a call that owns its own result");

    assert!(
        heard.said().contains(&"the session is over".to_owned()),
        "a turn that is ending says its own notice, not the one nobody took"
    );
    assert!(!heard.said().contains(&"watch out".to_owned()));
}

#[test]
fn what_a_call_told_the_session_goes_back_to_the_model_too() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        system_notice: Some("the workspace moved".to_owned()),
        ..ToolExecutionResult::success("done")
    };

    let wrote = wrote(&sink, &heard, &shown, false, ExecutedFeedback::default(), execution)
        .expect("a call that owns its own result");

    assert_eq!(wrote.suffix.messages().len(), 2, "the result and the notice both");
}

#[test]
fn a_command_that_finished_is_told_no_more_output_is_coming() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();

    wrote(
        &sink,
        &heard,
        &shown,
        true,
        ExecutedFeedback::default(),
        ToolExecutionResult::success("done"),
    )
    .expect("a call that owns its own result");

    assert_eq!(
        shown.commands.lock().expect("no panic held them").clone(),
        ["r-call".to_owned()]
    );
}

#[test]
fn what_a_call_carries_back_to_the_model_is_said_once_per_notice() {
    let sink = Rows::default();
    let heard = Heard::default();
    let shown = Shown::default();
    let execution = ToolExecutionResult {
        context_notices: vec!["the context is filling up".to_owned()],
        ..ToolExecutionResult::success("done")
    };

    wrote(&sink, &heard, &shown, false, ExecutedFeedback::default(), execution)
        .expect("a call that owns its own result");

    assert!(heard.said().contains(&"the context is filling up".to_owned()));
}
