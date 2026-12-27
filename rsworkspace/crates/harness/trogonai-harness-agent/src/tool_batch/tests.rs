use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_contracts::{
    CallPresentation, MutationOperation, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk,
    ToolSpec,
};
use trogonai_harness_text::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_tooling::mutation_apply::ChangeTrackerHandoff;
use trogonai_harness_types::lifecycle::FinishedTool;
use trogonai_harness_types::result::ToolOutcomeKind;
use trogonai_harness_types::{Role, ToolCallId, ToolImage, ToolLifecycleEvent, TurnId, UnixMillis};

use crate::parallel_execution::ParallelToolResult;
use crate::provider_calls::provider_executed_result;
use crate::runtime_deps::DiffMarkerStyles;
use crate::subagent_execution::turn_context::permission::RecordActivityError;
use crate::tool_contracts::{DeferredToolCompletion, SecondaryPublicationReport, SecondarySinkOutcome};
use crate::tool_presentation::{ProvisionalRow, ToolActionDescriber, ToolLifecycleSink};

use super::*;

/// A tool that is nothing but the kind of work it says it does.
pub(crate) struct Described {
    spec: ToolSpec,
    activity: ToolActivityKind,
}

impl Described {
    pub(crate) fn registered(name: &str, activity: ToolActivityKind) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: ToolSpec {
                name: tool(name),
                description: String::new(),
                input_schema: serde_json::json!({}),
                permission_target: PermissionTarget::ToolName,
                risk: ToolRisk::ReadOnly,
                permission_category: None,
            },
            activity,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Described {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(&self, _arguments: serde_json::Value, _context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::text(""))
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(self.activity)
    }
}

pub(crate) fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a static tool name")
}

pub(crate) fn call(id: &str, name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        tool(name),
        "{}".to_owned(),
    )
}

pub(crate) fn registry() -> Registry {
    let mut registry = Registry::new();
    for one in [
        Described::registered("write_file", ToolActivityKind::Write),
        Described::registered("edit_file", ToolActivityKind::Edit),
        Described::registered("read_file", ToolActivityKind::Read),
    ] {
        registry.register(one).expect("distinct names");
    }
    registry
}

fn memory() -> ToolResultMemory {
    ToolResultMemory::inline(0, 0, false)
}

fn contents(suffix: &TurnSuffix<'_>) -> Vec<String> {
    suffix
        .messages()
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

fn statuses(suffix: &TurnSuffix<'_>) -> Vec<ToolStatus> {
    suffix
        .messages()
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { status, .. } => Some(*status),
            _ => None,
        })
        .collect()
}

#[test]
fn what_the_person_said_while_approving_names_the_call_it_was_about() {
    let mut batch = StepBatch::new();
    batch.append_permission_feedback(
        &ToolCallId::new("q-call-access01").expect("a static call id"),
        &["", "read it after writing"],
    );

    assert_eq!(batch.pending_feedback().len(), 1);
    let feedback = &batch.pending_feedback()[0];
    assert!(feedback.is_permission_feedback());
    assert_eq!(feedback.content(), Some("read it after writing"));
    assert_eq!(feedback.tool_call_id().map(ToolCallId::as_str), Some("q-call-access01"));
}

#[derive(Default)]
struct Overheard {
    said: Mutex<Vec<String>>,
}

#[async_trait(?Send)]
impl PermissionFeedbackPublisher for Overheard {
    async fn push_user_feedback(&self, text: &str) {
        self.said.lock().expect("nothing else holds this").push(text.to_owned());
    }
}

#[test]
fn what_the_person_said_reaches_the_surface_as_well_as_the_model() {
    let mut batch = StepBatch::new();
    let surface = Overheard::default();

    futures_executor::block_on(append_permission_feedback_after_tool_result(
        &mut batch,
        &surface,
        &ToolCallId::new("q-call-access01").expect("a static call id"),
        &["", "read it after writing", "and say what changed"],
    ));

    assert_eq!(batch.pending_feedback().len(), 2);
    assert_eq!(
        *surface.said.lock().expect("nothing else holds this"),
        vec!["read it after writing".to_owned(), "and say what changed".to_owned()]
    );
}

#[test]
fn feedback_follows_every_result_of_the_step_it_answered() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let calls = [call("q-call-one", "run_command"), call("call_second", "run_command")];

    suffix.append_assistant_step(None, calls.to_vec());
    suffix.append_tool_result(
        &mut batch,
        &calls[0],
        "first command completed",
        None,
        ToolResultAccounting::default(),
        None,
    );
    batch.append_permission_feedback(&calls[0].id, &["first command feedback marker"]);
    suffix.append_tool_result(
        &mut batch,
        &calls[1],
        "second command completed",
        None,
        ToolResultAccounting::default(),
        None,
    );
    suffix.drain_pending_feedback(&mut batch);

    let roles: Vec<_> = suffix.messages().iter().map(Message::role).collect();
    assert_eq!(roles, vec![Role::Assistant, Role::Tool, Role::Tool, Role::User]);
    let last = suffix.messages().last().expect("four messages");
    assert!(last.is_permission_feedback());
    assert_eq!(last.tool_call_id().map(ToolCallId::as_str), Some("q-call-one"));
    assert!(batch.pending_feedback().is_empty());
}

#[test]
fn a_step_whose_every_call_failed_says_so() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let failing = ToolResultAccounting {
        counts_as_error: true,
        ..ToolResultAccounting::default()
    };

    suffix.append_tool_result(&mut batch, &call("c1", "read_file"), "no", None, failing, None);
    assert!(batch.all_tool_results_failed());
    suffix.append_tool_result(
        &mut batch,
        &call("c2", "read_file"),
        "yes",
        None,
        ToolResultAccounting::default(),
        None,
    );
    assert!(!batch.all_tool_results_failed());
    assert_eq!(batch.total_count(), 2);
    assert_eq!(batch.error_count(), 1);
}

#[test]
fn a_step_that_ran_nothing_has_not_failed_everything() {
    assert!(!StepBatch::new().all_tool_results_failed());
}

#[test]
fn a_result_with_no_outcome_of_its_own_is_read_from_whether_it_counted_as_a_failure() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    suffix.append_tool_result(
        &mut batch,
        &call("c1", "read_file"),
        "fine",
        None,
        ToolResultAccounting::default(),
        None,
    );
    suffix.append_tool_result(
        &mut batch,
        &call("c2", "read_file"),
        "not fine",
        None,
        ToolResultAccounting {
            counts_as_error: true,
            ..ToolResultAccounting::default()
        },
        None,
    );
    suffix.append_tool_result(
        &mut batch,
        &call("c3", "read_file"),
        "not fine either",
        None,
        ToolResultAccounting {
            counts_as_error: true,
            status: Some(PersistedToolStatus::Success),
            ..ToolResultAccounting::default()
        },
        None,
    );

    assert_eq!(
        statuses(&suffix),
        vec![ToolStatus::Success, ToolStatus::Error, ToolStatus::Success]
    );
}

#[test]
fn a_call_that_reports_its_failure_in_its_own_output_is_one_of_the_steps_failures() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let reading = call("c1", "read_file");

    suffix.append_ordinary_executed_result(
        &registry(),
        &mut batch,
        &reading,
        "Tool read_file failed: file not found",
        memory(),
        &ToolExecutionResult::success("Tool read_file failed: file not found"),
        None,
    );

    assert_eq!(batch.error_count(), 1);
    assert_eq!(statuses(&suffix), vec![ToolStatus::Error]);
    assert_eq!(suffix.completed_tool_names(), &[tool("read_file")]);
}

#[test]
fn only_a_call_that_changed_a_file_leaves_the_step_with_something_to_review() {
    let registry = registry();
    for (name, expected) in [("write_file", true), ("edit_file", true), ("read_file", false)] {
        let mut suffix = TurnSuffix::new();
        let mut batch = StepBatch::new();
        suffix.append_ordinary_executed_result(
            &registry,
            &mut batch,
            &call("c1", name),
            "done",
            memory(),
            &ToolExecutionResult::success("done"),
            None,
        );
        assert_eq!(batch.had_writes(), expected, "{name}");
    }
}

#[test]
fn a_step_that_changed_a_file_asks_the_model_to_read_it_back() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    suffix.append_ordinary_executed_result(
        &registry(),
        &mut batch,
        &call("c1", "write_file"),
        "done",
        memory(),
        &ToolExecutionResult::success("done"),
        None,
    );

    suffix.append_review_continuation(ReviewContinuation::Requested, &batch);

    assert_eq!(suffix.messages().last().and_then(Message::content), Some(REVIEW_PROMPT));
}

#[test]
fn a_step_with_nothing_to_review_is_not_asked_to() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    suffix.append_tool_result(
        &mut batch,
        &call("c1", "read_file"),
        "done",
        None,
        ToolResultAccounting::default(),
        None,
    );

    suffix.append_review_continuation(ReviewContinuation::Requested, &batch);
    assert_eq!(suffix.messages().len(), 1);

    batch.had_writes = true;
    suffix.append_review_continuation(ReviewContinuation::enabled(false), &batch);
    assert_eq!(suffix.messages().len(), 1);
}

#[test]
fn only_the_calls_marked_as_finished_are_remembered_by_name() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    suffix.append_tool_result(
        &mut batch,
        &call("c1", "read_file"),
        "done",
        None,
        ToolResultAccounting {
            records_completion: true,
            ..ToolResultAccounting::default()
        },
        None,
    );
    suffix.append_tool_result(
        &mut batch,
        &call("c2", "write_file"),
        "stopped",
        None,
        ToolResultAccounting::default(),
        None,
    );

    assert_eq!(suffix.completed_tool_names(), &[tool("read_file")]);
}

#[test]
fn a_result_left_out_of_the_step_count_still_reaches_the_model() {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    suffix.append_tool_result(
        &mut batch,
        &call("c1", "read_file"),
        "already answered elsewhere",
        Some(memory()),
        ToolResultAccounting {
            counts_toward_total: false,
            ..ToolResultAccounting::default()
        },
        None,
    );

    assert_eq!(batch.total_count(), 0);
    assert_eq!(suffix.messages().len(), 1);
    assert!(!batch.all_tool_results_failed());
}

#[test]
fn a_turn_hands_over_what_it_accumulated() {
    let mut suffix = TurnSuffix::new();
    suffix.append_assistant_step(Some("thinking".to_owned()), Vec::new());
    assert_eq!(suffix.into_messages().len(), 1);
}

/// A sink that keeps every row it was handed.
#[derive(Default)]
pub(crate) struct Rows {
    pub(crate) events: Mutex<Vec<ToolLifecycleEvent>>,
}

impl ToolLifecycleSink for Rows {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        self.events.lock().expect("no panic held the rows").push(event);
        Ok(())
    }
}

/// Each closed row's call id and how it ended, in the order they closed.
pub(crate) fn ended(sink: &Rows) -> Vec<(String, ToolOutcomeKind)> {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => {
                Some((finished.id.call.as_str().to_owned(), finished.outcome.kind))
            }
            _ => None,
        })
        .collect()
}

/// A sink that refuses every row it is handed.
pub(crate) struct NoRows;

impl ToolLifecycleSink for NoRows {
    fn push(&self, _event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        Err(LifecycleDeliveryFailedError)
    }
}

/// A describer that says what it was asked about.
pub(crate) struct Words;

impl ToolActionDescriber for Words {
    fn describe(
        &self,
        call: &ToolCall,
        _file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("doing {}", call.name)
    }

    fn describe_completed(
        &self,
        call: &ToolCall,
        _file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("did {}", call.name)
    }

    fn describe_denied(
        &self,
        call: &ToolCall,
        _file_display_path: Option<&str>,
        label: &str,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("{label} {}", call.name)
    }
}

/// Everything the batch said, other than into the transcript.
#[derive(Default)]
pub(crate) struct Heard {
    notices: Mutex<Vec<String>>,
    pub(crate) rejected: Mutex<Vec<String>>,
    pub(crate) activity: Mutex<Vec<(String, ToolActivityPhase)>>,
}

impl Heard {
    /// Everything that was said to the person, in the order it was said.
    pub(crate) fn said(&self) -> Vec<String> {
        self.notices.lock().expect("no panic held the notices").clone()
    }
}

#[async_trait(?Send)]
impl NoticeSink for Heard {
    async fn push_system(&self, text: &str) {
        self.notices
            .lock()
            .expect("no panic held the notices")
            .push(text.to_owned());
    }
}

#[async_trait(?Send)]
impl RejectedCallRecorder for Heard {
    async fn record(&self, call: &ToolCall, _model_output: &str, _command_result_json: Option<&str>) {
        self.rejected
            .lock()
            .expect("no panic held the rejections")
            .push(call.id.as_str().to_owned());
    }
}

#[async_trait(?Send)]
impl ToolActivityRecorder for Heard {
    async fn record(
        &self,
        call_id: &ToolCallId,
        _tool_name: &ToolName,
        phase: ToolActivityPhase,
    ) -> Result<(), RecordActivityError> {
        self.activity
            .lock()
            .expect("no panic held the activity")
            .push((call_id.as_str().to_owned(), phase));
        Ok(())
    }
}

/// A publisher that reports whatever the test gave it.
pub(crate) struct Publisher(pub(crate) SecondaryPublicationReport);

#[async_trait(?Send)]
impl CommittedFilePublisher for Publisher {
    async fn publish(&self, _handoff: &CommittedFileHandoff) -> SecondaryPublicationReport {
        self.0
    }
}

/// A late-result publisher that reports whatever the test gave it.
struct Late(TransportPublicationOutcome);

#[async_trait(?Send)]
impl DeferredCompletionPublisher for Late {
    async fn publish(&self, _completion: &DeferredToolCompletion) -> TransportPublicationOutcome {
        self.0
    }
}

const BATCH_TURN: TurnId = TurnId::new(4);

pub(crate) fn markers() -> DiffMarkerStyles {
    DiffMarkerStyles::default()
}

pub(crate) fn rows<'batch>(
    sink: &'batch dyn ToolLifecycleSink,
    registry: &'batch Registry,
    diff_markers: &'batch DiffMarkerStyles,
) -> StatusRowContext<'batch> {
    StatusRowContext {
        sink,
        describer: &Words,
        registry,
        turn: BATCH_TURN,
        advertised_dynamic_tool_names: &[],
        diff_markers,
        subagent_status_renderer: None,
    }
}

pub(crate) fn batch_recording<'batch>(
    rows: &'batch StatusRowContext<'batch>,
    heard: &'batch Heard,
) -> BatchRecording<'batch> {
    BatchRecording {
        rows,
        notices: heard,
        rejected: Some(heard),
        failed: None,
        inner_usage: None,
        network: None,
        activity: Some(heard),
        tracer: &TRACER,
        trace_context: TraceContext::default(),
        telemetry: None,
    }
}

static TRACER: std::sync::LazyLock<Tracer> = std::sync::LazyLock::new(Tracer::disabled);

pub(crate) fn preparation() -> OutputPreparation {
    OutputPreparation {
        store_available: false,
        limit: OutputLimit::DEFAULT,
    }
}

fn ran(call: &ToolCall, execution: ToolExecutionResult) -> ParallelToolAttempt {
    ParallelToolAttempt::Completed(Box::new(ParallelToolResult {
        call_id: call.id.clone(),
        tool_name: call.name.clone(),
        execution,
    }))
}

fn batch_call<'batch>(call: &'batch ToolCall) -> BatchCall<'batch> {
    BatchCall {
        call,
        precomputed: None,
        start: AuthoritativeStart::Published,
        settled: false,
    }
}

pub(crate) fn committed_handoff() -> CommittedFileHandoff {
    let preview = FileChangePreview::new(
        PreviewPath::new("src/main.rs".to_owned(), 4, false).expect("a path with a basename"),
        vec![PreviewRow::Addition {
            new_line: Some(1),
            text: "fn main() {}".to_owned(),
        }],
        PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("rows that agree with the summary");
    CommittedFileHandoff::new(
        preview,
        ChangeTrackerHandoff {
            operation: MutationOperation::Write,
            raw_path: "src/main.rs".to_owned(),
            previous_content: None,
            committed_content: trogonai_harness_types::ContentHash::of(b"fn main() {}\n"),
            committed_at: UnixMillis::new(1_700_000_000_000),
        },
    )
}

/// A committed change to the file at `path`.
pub(crate) fn committed_at(path: &str) -> CommittedFileHandoff {
    let mut handoff = committed_handoff();
    handoff.tracker.raw_path = path.to_owned();
    handoff
}

fn committed_execution() -> ToolExecutionResult {
    let mut execution = ToolExecutionResult::success("wrote src/main.rs");
    execution.prepared_result_memory = Some(ToolResultMemory::inline(17, 17, false));
    execution
}

fn published() -> SecondaryPublicationReport {
    SecondaryPublicationReport {
        diff: SecondarySinkOutcome::Published,
        tracker: SecondarySinkOutcome::Published,
    }
}

#[test]
fn every_call_that_ran_leaves_one_result_in_the_transcript() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let calls = [call("a-call", "read_file"), call("b-call", "read_file")];
    let attempts = [
        ran(&calls[0], ToolExecutionResult::success("first")),
        ran(&calls[1], ToolExecutionResult::success("second")),
    ];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    let cancelled = futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&calls[0]), batch_call(&calls[1])],
        &attempts,
    ))
    .expect("a sink that accepts everything");

    assert!(cancelled.is_none());
    assert_eq!(statuses(&suffix), vec![ToolStatus::Success; 2]);
    assert_eq!(batch.total_count(), 2);
    assert_eq!(batch.error_count(), 0);
    assert_eq!(
        *heard.activity.lock().expect("no panic held the activity"),
        vec![
            ("a-call".to_owned(), ToolActivityPhase::Succeeded),
            ("b-call".to_owned(), ToolActivityPhase::Succeeded),
        ]
    );
}

#[test]
fn parallel_results_keep_images_for_the_next_model_request() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");
    let image = ToolImage {
        data: "iVBORw0KGgo=".to_owned(),
        mime_type: "image/png".to_owned(),
    };
    let attempts = [ran(
        &one,
        ToolExecutionResult {
            images: vec![image.clone()],
            ..ToolExecutionResult::success("preview")
        },
    )];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&one)],
        &attempts,
    ))
    .expect("a sink that accepts everything");

    let Message::ToolResult {
        memory: Some(memory), ..
    } = &suffix.messages()[0]
    else {
        panic!("the parallel call produced a remembered tool result");
    };
    assert_eq!(memory.images(), [image]);
}

#[test]
fn the_first_call_that_was_stopped_is_the_one_the_batch_answers_with() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let calls = [call("a-call", "read_file"), call("b-call", "read_file")];
    let attempts = [
        ParallelToolAttempt::Cancelled { dispatched: false },
        ParallelToolAttempt::Cancelled { dispatched: false },
    ];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    let cancelled = futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&calls[0]), batch_call(&calls[1])],
        &attempts,
    ))
    .expect("a sink that accepts everything");

    assert_eq!(cancelled.map(|call| call.id), Some(calls[0].id.clone()));
    assert!(suffix.messages().is_empty());
    assert_eq!(batch.total_count(), 0);
}

#[test]
fn a_call_stopped_mid_run_may_have_executed_and_one_never_started_was_cancelled() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let calls = [call("a-call", "read_file"), call("b-call", "read_file")];
    let attempts = [
        ParallelToolAttempt::Cancelled { dispatched: true },
        ParallelToolAttempt::Cancelled { dispatched: false },
    ];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    let cancelled = futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&calls[0]), batch_call(&calls[1])],
        &attempts,
    ))
    .expect("a sink that accepts everything");

    assert_eq!(cancelled.map(|call| call.id), Some(calls[0].id.clone()));
    assert_eq!(
        ended(&sink),
        vec![
            ("a-call".to_owned(), ToolOutcomeKind::Unknown),
            ("b-call".to_owned(), ToolOutcomeKind::Cancelled),
        ]
    );
}

#[test]
fn a_call_nothing_ran_reads_as_stopped_rather_than_as_a_missing_result() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let calls = [call("a-call", "read_file"), call("b-call", "read_file")];
    let attempts = [ran(&calls[0], ToolExecutionResult::success("first"))];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    let cancelled = futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&calls[0]), batch_call(&calls[1])],
        &attempts,
    ))
    .expect("a sink that accepts everything");

    assert_eq!(cancelled.map(|call| call.id), Some(calls[1].id.clone()));
    assert_eq!(batch.total_count(), 1);
}

#[test]
fn a_call_that_did_not_do_what_it_was_asked_counts_against_the_step() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");
    let mut execution = ToolExecutionResult::success("no such file");
    execution.status = ToolExecutionStatus::Failure;
    let attempts = [ran(&one, execution)];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&one)],
        &attempts,
    ))
    .expect("a sink that accepts everything");

    assert_eq!(statuses(&suffix), vec![ToolStatus::Error]);
    assert_eq!(batch.error_count(), 1);
    assert_eq!(
        *heard.activity.lock().expect("no panic held the activity"),
        vec![("a-call".to_owned(), ToolActivityPhase::Failed)]
    );
}

#[test]
fn a_result_the_step_already_had_is_written_down_without_being_run_again() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");
    let precomputed = ToolExecutionResult::success("already known");
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[BatchCall {
            call: &one,
            precomputed: Some(&precomputed),
            start: AuthoritativeStart::Published,
            settled: true,
        }],
        &[],
    ))
    .expect("a sink that accepts everything");

    assert_eq!(statuses(&suffix), vec![ToolStatus::Success]);
    assert!(heard.activity.lock().expect("no panic held the activity").is_empty());
}

#[test]
fn a_call_whose_arguments_were_not_one_document_is_noted_as_thrown_out() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = ToolCall::local(
        ToolCallId::new("a-call").expect("a static call id"),
        tool("read_file"),
        "{".to_owned(),
    );
    let precomputed = ToolExecutionResult::success("arguments were not JSON");
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[BatchCall {
            call: &one,
            precomputed: Some(&precomputed),
            start: AuthoritativeStart::Published,
            settled: false,
        }],
        &[],
    ))
    .expect("a sink that accepts everything");

    assert_eq!(
        *heard.rejected.lock().expect("no panic held the rejections"),
        vec!["a-call".to_owned()]
    );
}

#[test]
fn what_a_call_asked_the_next_request_to_carry_goes_out_with_it() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");
    let mut execution = ToolExecutionResult::success("read it");
    execution.context_notices = vec!["the file moved".to_owned()];
    let attempts = [ran(&one, execution)];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&one)],
        &attempts,
    ))
    .expect("a sink that accepts everything");

    assert_eq!(
        *heard.notices.lock().expect("no panic held the notices"),
        vec!["the file moved".to_owned()]
    );
}

#[test]
fn a_batch_whose_rows_go_nowhere_stops_rather_than_writing_half_of_them() {
    let registry = registry();
    let styles = markers();
    let sink = NoRows;
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");
    let attempts = [ran(&one, ToolExecutionResult::success("read it"))];
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();

    let delivered = futures_executor::block_on(assemble_parallel_tool_results(
        &mut suffix,
        &mut batch,
        &mut open_rows,
        &recording,
        preparation(),
        &[batch_call(&one)],
        &attempts,
    ));

    assert!(delivered.is_err());
    assert!(suffix.messages().is_empty());
}

fn committed_recording<'commit>(
    rows: &'commit StatusRowContext<'commit>,
    heard: &'commit Heard,
    publisher: &'commit Publisher,
) -> CommittedFileRecording<'commit> {
    CommittedFileRecording {
        rows,
        notices: heard,
        publisher,
        deferred: None,
        tracer: &TRACER,
        trace_context: TraceContext::default(),
        language: None,
    }
}

fn committed_call<'commit>(
    one: &'commit ToolCall,
    execution: &'commit ToolExecutionResult,
    handoff: &'commit CommittedFileHandoff,
) -> CommittedCall<'commit> {
    CommittedCall {
        call: one,
        row_call: one,
        execution,
        handoff,
        row: VisibleRow::Open,
        file_display_path: Some("src/main.rs"),
    }
}

#[test]
fn a_committed_change_is_written_down_as_a_write_that_completed() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let publisher = Publisher(published());
    let rows = rows(&sink, &registry, &styles);
    let recording = committed_recording(&rows, &heard, &publisher);
    let one = call("a-call", "write_file");
    let execution = committed_execution();
    let handoff = committed_handoff();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    futures_executor::block_on(process_committed_file_result(
        &mut suffix,
        &mut batch,
        &recording,
        committed_call(&one, &execution, &handoff),
    ));

    assert_eq!(statuses(&suffix), vec![ToolStatus::Success]);
    assert_eq!(batch.total_count(), 1);
    assert!(batch.had_writes());
    assert!(heard.notices.lock().expect("no panic held the notices").is_empty());
}

#[test]
fn committed_results_keep_images_for_the_next_model_request() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let publisher = Publisher(published());
    let rows = rows(&sink, &registry, &styles);
    let recording = committed_recording(&rows, &heard, &publisher);
    let one = call("a-call", "write_file");
    let image = ToolImage {
        data: "iVBORw0KGgo=".to_owned(),
        mime_type: "image/png".to_owned(),
    };
    let mut execution = committed_execution();
    execution.images = vec![image.clone()];
    let handoff = committed_handoff();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    futures_executor::block_on(process_committed_file_result(
        &mut suffix,
        &mut batch,
        &recording,
        committed_call(&one, &execution, &handoff),
    ));

    let Message::ToolResult {
        memory: Some(memory), ..
    } = &suffix.messages()[0]
    else {
        panic!("the committed call produced a remembered tool result");
    };
    assert_eq!(memory.images(), [image]);
}

#[test]
fn a_commit_whose_surfaces_failed_says_so_once_and_keeps_the_change() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let publisher = Publisher(SecondaryPublicationReport {
        diff: SecondarySinkOutcome::Failed,
        tracker: SecondarySinkOutcome::Published,
    });
    let rows = rows(&sink, &registry, &styles);
    let recording = committed_recording(&rows, &heard, &publisher);
    let one = call("a-call", "write_file");
    let execution = ToolExecutionResult::success("wrote src/main.rs");
    let handoff = committed_handoff();
    let clock = trogonai_harness_host::memory::FixedClock::new();
    clock.advance(std::time::Duration::from_millis(123));
    let mut suffix = TurnSuffix::new().with_clock(&clock);
    suffix.append_assistant_step(None, vec![one.clone()]);
    let mut batch = StepBatch::new();

    futures_executor::block_on(process_committed_file_result(
        &mut suffix,
        &mut batch,
        &recording,
        committed_call(&one, &execution, &handoff),
    ));

    assert_eq!(
        *heard.notices.lock().expect("no panic held the notices"),
        vec![DEGRADED_REPORTING_NOTICE.to_owned()]
    );
    assert_eq!(statuses(&suffix), vec![ToolStatus::Success]);
    clock.advance(std::time::Duration::from_millis(1000));
    let saved = crate::execution_memory::build_execution_memory(&clock, suffix.messages()).unwrap();
    assert_eq!(
        saved.tool_steps[0].tool_results[0].created_at,
        Some(trogonai_harness_types::UnixMillis::new(123))
    );
    let restored =
        trogonai_harness_session::parse_durable_execution(&trogonai_harness_session::durable_execution_json(&saved))
            .unwrap();
    assert_eq!(
        restored.tool_steps[0].tool_results[0].created_at,
        Some(trogonai_harness_types::UnixMillis::new(123))
    );
}

#[test]
fn a_late_result_with_nowhere_to_go_leaves_the_commit_reported_short() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let publisher = Publisher(published());
    let rows = rows(&sink, &registry, &styles);
    let recording = committed_recording(&rows, &heard, &publisher);
    let one = call("a-call", "write_file");
    let mut execution = ToolExecutionResult::success("wrote src/main.rs");
    execution.deferred_tool_completion = Some(DeferredToolCompletion::new("transport_a", "wrote it"));
    let handoff = committed_handoff();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    futures_executor::block_on(process_committed_file_result(
        &mut suffix,
        &mut batch,
        &recording,
        committed_call(&one, &execution, &handoff),
    ));

    assert_eq!(
        *heard.notices.lock().expect("no panic held the notices"),
        vec![DEGRADED_REPORTING_NOTICE.to_owned()]
    );
}

#[test]
fn a_late_result_that_reached_the_model_leaves_nothing_to_say() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let publisher = Publisher(published());
    let late = Late(TransportPublicationOutcome::Published);
    let rows = rows(&sink, &registry, &styles);
    let mut recording = committed_recording(&rows, &heard, &publisher);
    recording.deferred = Some(&late);
    let one = call("a-call", "write_file");
    let mut execution = committed_execution();
    execution.deferred_tool_completion = Some(DeferredToolCompletion::new("transport_a", "wrote it"));
    let handoff = committed_handoff();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    futures_executor::block_on(process_committed_file_result(
        &mut suffix,
        &mut batch,
        &recording,
        committed_call(&one, &execution, &handoff),
    ));

    assert!(heard.notices.lock().expect("no panic held the notices").is_empty());
}

#[test]
fn a_commit_whose_row_could_not_close_is_reported_short_but_still_lands() {
    let registry = registry();
    let styles = markers();
    let sink = NoRows;
    let heard = Heard::default();
    let publisher = Publisher(published());
    let rows = rows(&sink, &registry, &styles);
    let recording = committed_recording(&rows, &heard, &publisher);
    let one = call("a-call", "write_file");
    let execution = ToolExecutionResult::success("wrote src/main.rs");
    let handoff = committed_handoff();
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();

    futures_executor::block_on(process_committed_file_result(
        &mut suffix,
        &mut batch,
        &recording,
        committed_call(&one, &execution, &handoff),
    ));

    assert_eq!(
        *heard.notices.lock().expect("no panic held the notices"),
        vec![DEGRADED_REPORTING_NOTICE.to_owned()]
    );
    assert_eq!(statuses(&suffix), vec![ToolStatus::Success]);
    assert!(batch.had_writes());
}
fn unexecuted(
    recording: &BatchRecording<'_>,
    call: &ToolCall,
    reason: UnexecutedCall,
) -> (TurnSuffix<'static>, StepBatch, Result<(), LifecycleDeliveryFailedError>) {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let mut open_rows = ProvisionalToolStatuses::new();
    let delivered = append_unexecuted_result(&mut suffix, &mut batch, &mut open_rows, recording, call, reason);
    (suffix, batch, delivered)
}

fn ending(sink: &Rows) -> FinishedTool {
    sink.events
        .lock()
        .expect("no panic held the rows")
        .iter()
        .find_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.clone()),
            _ => None,
        })
        .expect("a row that closed")
}

#[test]
fn a_call_whose_targets_moved_is_written_down_as_never_having_run() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");

    let (suffix, _batch, delivered) = unexecuted(&recording, &one, UnexecutedCall::ApplicableTargetsChanged);

    assert!(delivered.is_ok());
    assert_eq!(statuses(&suffix), vec![ToolStatus::Error]);
    assert_eq!(contents(&suffix), vec!["Not executed".to_owned()]);
    let closed = ending(&sink);
    assert_eq!(closed.outcome.kind, ToolOutcomeKind::Denied);
    assert_eq!(closed.outcome.summary, "Not executed read_file");
}

#[test]
fn a_call_deferred_by_new_instructions_is_told_to_be_reissued() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");

    let (suffix, _batch, delivered) = unexecuted(&recording, &one, UnexecutedCall::ContextChanged);

    assert!(delivered.is_ok());
    assert_eq!(statuses(&suffix), vec![ToolStatus::Error]);
    assert_eq!(
        contents(&suffix),
        vec![ToolDeferral::ContextChanged.output().to_owned()]
    );
    let closed = ending(&sink);
    assert_eq!(closed.outcome.kind, ToolOutcomeKind::Deferred);
    assert_eq!(
        closed.outcome.summary,
        "Reading project instructions before continuing: read_file"
    );
}

#[test]
fn a_call_that_never_ran_is_not_one_of_the_calls_the_step_tried() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");

    let (_suffix, batch, delivered) = unexecuted(&recording, &one, UnexecutedCall::LiveAuthorityDenied);

    assert!(delivered.is_ok());
    assert_eq!(batch.total_count(), 0);
    assert_eq!(batch.error_count(), 0);
    assert!(!batch.had_writes());
}

#[test]
fn a_row_that_could_not_close_leaves_the_model_told_nothing() {
    let registry = registry();
    let styles = markers();
    let sink = NoRows;
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let one = call("a-call", "read_file");

    for reason in [UnexecutedCall::LiveAuthorityUnavailable, UnexecutedCall::ContextChanged] {
        let (suffix, _batch, delivered) = unexecuted(&recording, &one, reason);

        assert!(delivered.is_err());
        assert!(suffix.messages().is_empty());
    }
}

#[test]
fn every_reason_a_call_did_not_run_keeps_its_own_word() {
    assert_eq!(
        [
            UnexecutedCall::ApplicableTargetsChanged,
            UnexecutedCall::LiveAuthorityDenied,
            UnexecutedCall::LiveAuthorityUnavailable,
            UnexecutedCall::ContextChanged,
        ]
        .map(UnexecutedCall::label),
        [
            "applicable_targets_changed",
            "live_authority_denied",
            "live_authority_unavailable",
            "context_deferred",
        ]
    );
    assert_eq!(
        UnexecutedCall::LiveAuthorityDenied.deferral(),
        ToolDeferral::NotExecuted
    );
    assert_eq!(UnexecutedCall::ContextChanged.deferral(), ToolDeferral::ContextChanged);
}
fn provider_call(id: &str, name: &str, result: &str) -> ToolCall {
    ToolCall::provider_executed(
        ToolCallId::new(id).expect("a static call id"),
        tool(name),
        "{}".to_owned(),
        result.to_owned(),
    )
}

fn already_ran(call: &ToolCall) -> ToolExecutionResult {
    provider_executed_result(call).expect("a call the provider ran")
}

fn provider_executed(
    statuses: &ProvisionalToolStatuses,
    recording: &BatchRecording<'_>,
    call: &ToolCall,
) -> (TurnSuffix<'static>, StepBatch, Result<(), LifecycleDeliveryFailedError>) {
    let mut suffix = TurnSuffix::new();
    let mut batch = StepBatch::new();
    let execution = already_ran(call);
    let written = append_provider_executed_result(
        &mut suffix,
        &mut batch,
        statuses,
        recording,
        preparation(),
        call,
        &execution,
    );
    (suffix, batch, written)
}

#[test]
fn a_call_the_provider_ran_is_written_down_without_being_dispatched() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let open_rows = ProvisionalToolStatuses::new();
    let one = provider_call("a-call", "read_file", "the file says hello");

    let (suffix, batch, written) = provider_executed(&open_rows, &recording, &one);

    assert!(written.is_ok());
    assert_eq!(statuses(&suffix), vec![ToolStatus::Success]);
    assert_eq!(contents(&suffix), vec!["the file says hello".to_owned()]);
    assert_eq!(batch.total_count(), 1);
    assert_eq!(batch.error_count(), 0);
    assert!(sink.events.lock().expect("no panic held the rows").is_empty());
}

#[test]
fn a_provider_result_that_reads_as_a_failure_counts_against_the_step() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let open_rows = ProvisionalToolStatuses::new();
    let one = provider_call("a-call", "read_file", "Tool read_file failed: file not found");

    let (suffix, batch, written) = provider_executed(&open_rows, &recording, &one);

    assert!(written.is_ok());
    assert_eq!(statuses(&suffix), vec![ToolStatus::Error]);
    assert_eq!(batch.error_count(), 1);
    assert!(suffix.completed_tool_names().is_empty());
}

#[test]
fn a_provider_search_nobody_was_watching_gets_a_row_of_its_own() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let open_rows = ProvisionalToolStatuses::new();
    let one = provider_call("a-call", "perplexity_search", "three results");

    let (_suffix, _batch, written) = provider_executed(&open_rows, &recording, &one);

    assert!(written.is_ok());
    let events = sink.events.lock().expect("no panic held the rows");
    assert!(matches!(
        events.first(),
        Some(ToolLifecycleEvent::AuthoritativeStarted(_))
    ));
    assert!(matches!(events.last(), Some(ToolLifecycleEvent::Terminal(_))));
}

#[test]
fn a_call_already_being_shown_is_closed_under_the_row_the_person_saw() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let mut open_rows = ProvisionalToolStatuses::new();
    let one = provider_call("a-call", "read_file", "the file says hello");
    open_rows
        .publish(
            &sink,
            &TRACER,
            BATCH_TURN,
            ProvisionalRow {
                tool_id: "a-call",
                tool_name: &one.name,
                activity_kind: ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("a sink that accepts everything");

    let (_suffix, _batch, written) = provider_executed(&open_rows, &recording, &one);

    assert!(written.is_ok());
    let closed = ending(&sink);
    assert_eq!(closed.id.call, one.id);
    assert_eq!(closed.outcome.kind, ToolOutcomeKind::Completed);
}

fn answered(calls: Vec<ToolCall>) -> ProviderCompletion {
    ProviderCompletion {
        finish_reason: Some(trogonai_harness_types::FinishReason::Stop),
        tool_calls: calls,
        ..ProviderCompletion::default()
    }
}

#[test]
fn work_the_provider_already_did_is_written_down_once_the_turn_comes_back() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let open_rows = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let completion = answered(vec![
        provider_call("a-call", "read_file", "the file says hello"),
        provider_call("b-call", "perplexity_search", "three results"),
    ]);

    materialize_confirmed_provider_tools(&mut suffix, &open_rows, &recording, preparation(), &completion)
        .expect("a sink that accepts everything");

    assert_eq!(
        suffix.messages().iter().map(Message::role).collect::<Vec<_>>(),
        vec![Role::Assistant, Role::Tool, Role::Tool]
    );
    assert_eq!(
        contents(&suffix),
        vec!["the file says hello".to_owned(), "three results".to_owned()]
    );
}

#[test]
fn work_the_transcript_already_holds_is_not_written_down_twice() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let open_rows = ProvisionalToolStatuses::new();
    let already = provider_call("a-call", "read_file", "the file says hello");
    let completion = answered(vec![already.clone()]);
    let mut suffix = TurnSuffix::new();
    let (mut suffix, _batch, _written) = {
        let mut batch = StepBatch::new();
        let execution = already_ran(&already);
        let written = append_provider_executed_result(
            &mut suffix,
            &mut batch,
            &open_rows,
            &recording,
            preparation(),
            &already,
            &execution,
        );
        (suffix, batch, written)
    };

    materialize_confirmed_provider_tools(&mut suffix, &open_rows, &recording, preparation(), &completion)
        .expect("a sink that accepts everything");

    assert_eq!(contents(&suffix), vec!["the file says hello".to_owned()]);
}

#[test]
fn a_local_call_is_left_for_the_dispatcher() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let open_rows = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let completion = answered(vec![call("a-call", "read_file")]);

    materialize_confirmed_provider_tools(&mut suffix, &open_rows, &recording, preparation(), &completion)
        .expect("a sink that accepts everything");

    assert!(suffix.messages().is_empty());
}

#[test]
fn an_answer_the_decoder_refused_is_not_written_down_as_an_answer() {
    let registry = registry();
    let styles = markers();
    let sink = Rows::default();
    let heard = Heard::default();
    let rows = rows(&sink, &registry, &styles);
    let recording = batch_recording(&rows, &heard);
    let open_rows = ProvisionalToolStatuses::new();
    let mut suffix = TurnSuffix::new();
    let one = provider_call("a-call", "read_file", "the file says hello");
    let completion = ProviderCompletion {
        tool_calls: vec![one.clone(), one],
        ..answered(Vec::new())
    };

    materialize_confirmed_provider_tools(&mut suffix, &open_rows, &recording, preparation(), &completion)
        .expect("a sink that accepts everything");

    assert!(suffix.messages().is_empty());
}
