use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_output::compaction_activity::{CompactionError, ErrorProvenance, Origin, State};
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::{ModelId, NoticeTone, ToolName, TurnId};

use super::{
    CooperativePromptApp, CooperativeWork, PromptFailure, PromptFailureKind, WorkerSurfaceTick,
    compaction_error_handled, format_error_body, format_tool_execution_error, process_next_cooperative_prompt,
};
use crate::parallel_execution::ToolRunError;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use crate::worker_event::WorkerEvent;
use crate::worker_runtime::WorkerRuntime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Tick,
    Flush,
    Process,
}

struct App {
    worker: WorkerRuntime,
    steps: Vec<Step>,
    process_failure: Option<PromptFailure>,
}

impl App {
    fn queued(process_failure: Option<PromptFailure>, tracer: &Tracer) -> Self {
        let mut worker = WorkerRuntime::new();
        worker
            .enqueue_prompt(prompt("hello"), tracer)
            .expect("an empty worker accepts a prompt");
        Self {
            worker,
            steps: Vec::new(),
            process_failure,
        }
    }
}

impl WorkerSurfaceTick for App {
    type Error = &'static str;

    fn tick_worker_surface(&mut self) -> Result<(), Self::Error> {
        self.steps.push(Step::Tick);
        Ok(())
    }
}

#[async_trait::async_trait(?Send)]
impl CooperativePromptApp for App {
    fn worker_runtime(&mut self) -> &mut WorkerRuntime {
        &mut self.worker
    }

    fn flush_frame(&mut self) -> Result<(), Self::Error> {
        self.steps.push(Step::Flush);
        Ok(())
    }

    async fn process_queued_prompt(&mut self, _prompt: QueuedPrompt) -> Result<(), PromptFailure> {
        self.steps.push(Step::Process);
        self.process_failure.take().map_or(Ok(()), Err)
    }
}

fn prompt(text: &str) -> QueuedPrompt {
    QueuedPrompt::new(
        text,
        PromptRoute {
            model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
            authorization: Credential::new("secret").expect("a non-empty credential").into(),
            credential_source: None,
        },
        PermissionSnapshot {
            mode: PermissionMode::Ask,
        },
    )
}

#[test]
fn admission_is_presented_before_prompt_work_and_then_finishes() {
    let tracer = Tracer::disabled();
    let mut app = App::queued(None, &tracer);

    futures_executor::block_on(process_next_cooperative_prompt(&mut app, &tracer))
        .expect("every surface step succeeds");

    assert_eq!(app.steps, [Step::Tick, Step::Flush, Step::Process]);
    assert!(!app.worker.is_processing());
}

#[test]
fn a_prompt_failure_becomes_one_plain_worker_notice() {
    let tracer = Tracer::disabled();
    let mut app = App::queued(
        Some(PromptFailure::new("SyntaxError", PromptFailureKind::SyntaxError)),
        &tracer,
    );

    futures_executor::block_on(process_next_cooperative_prompt(&mut app, &tracer))
        .expect("prompt failures travel through events");

    let events = app.worker.take_events();
    let WorkerEvent::ErrorText(notice) = &events[1] else {
        panic!("the begin event is followed by the failure notice");
    };
    assert_eq!(notice.topic, "system");
    assert_eq!(notice.tone, NoticeTone::Error);
    assert!(notice.body.contains("invalid JSON syntax"));
    assert!(notice.body.contains("SyntaxError"));
    assert!(!notice.body.contains("\u{1b}["));
    assert!(!notice.body.ends_with('\n'));
    assert!(!app.worker.is_processing());
}

#[test]
fn route_recovery_stop_is_not_reported_twice() {
    let tracer = Tracer::disabled();
    let mut app = App::queued(
        Some(PromptFailure::new(
            "RouteRecoveryStopped",
            PromptFailureKind::RouteRecoveryStopped,
        )),
        &tracer,
    );

    futures_executor::block_on(process_next_cooperative_prompt(&mut app, &tracer))
        .expect("a recovery stop is an ordinary prompt ending");

    assert_eq!(app.worker.take_events().len(), 1);
    assert!(!app.worker.is_processing());
}

#[test]
fn connection_setup_failures_have_stable_plain_messages() {
    assert_eq!(
        format_error_body(
            "request failed",
            &PromptFailure::new("ConnectionSetupTimedOut", PromptFailureKind::ConnectionSetupTimedOut,),
        ),
        "Connection setup timed out after 30 seconds."
    );
    assert_eq!(
        format_error_body(
            "request failed",
            &PromptFailure::new("TlsInitializationFailed", PromptFailureKind::TlsInitializationFailed,),
        ),
        "Connection setup failed: TLS could not be initialized."
    );
}

#[test]
fn tool_execution_errors_use_the_shared_failure_contract() {
    let tool = ToolName::new("write_file").expect("a well-formed tool name");
    let body = format_tool_execution_error(&tool, &ToolRunError::Failed("FileNotFound".to_owned()));

    assert!(body.contains("write_file"));
    assert!(body.contains("FileNotFound"));
    assert!(body.contains("tool_execution_failed"));
}

#[test]
fn tool_argument_failures_include_detail_and_correction() {
    let tool = ToolName::new("edit_file").expect("a well-formed tool name");
    let body = format_tool_execution_error(&tool, &ToolRunError::Failed("SyntaxError".to_owned()));

    assert!(body.contains("invalid JSON syntax"));
    assert!(body.contains("valid JSON"));
}

#[test]
fn compaction_activity_error_routing_requires_exact_operation_and_turn() {
    let mut registry = State::default();
    let operation = registry.begin(Origin::Manual, Some(7), UnixMillis::new(0));
    let task = CooperativeWork::CompactContext {
        turn_id: TurnId::new(7),
        operation_id: Some(operation),
    };
    let provenance = ErrorProvenance {
        operation_id: operation,
        turn_id: Some(7),
        err: CompactionError::InvalidCompactionHandoff,
    };

    assert!(compaction_error_handled(
        task,
        Some(&provenance),
        CompactionError::InvalidCompactionHandoff,
    ));
    assert!(!compaction_error_handled(
        task,
        None,
        CompactionError::InvalidCompactionHandoff,
    ));
    assert!(!compaction_error_handled(
        task,
        Some(&provenance),
        CompactionError::OutOfMemory,
    ));

    let stale_operation = ErrorProvenance {
        operation_id: registry.begin(Origin::Manual, Some(7), UnixMillis::new(0)),
        ..provenance
    };
    assert!(!compaction_error_handled(task, Some(&stale_operation), provenance.err,));

    let stale_turn = ErrorProvenance {
        turn_id: Some(8),
        ..provenance
    };
    assert!(!compaction_error_handled(task, Some(&stale_turn), provenance.err));

    let mut queued = prompt("next");
    queued.turn_id = TurnId::new(7);
    let prompt = CooperativeWork::Prompt(&queued);
    assert!(compaction_error_handled(prompt, Some(&provenance), provenance.err));
    assert!(!compaction_error_handled(prompt, Some(&stale_turn), provenance.err));
    assert!(!compaction_error_handled(prompt, None, provenance.err));
}
