use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_agent::runtime_deps::DiffMarkerStyles;
use trogonai_harness_agent::tool_presentation::{
    DeniedStatusLabel, ExecutedRow, StatusRowContext, VisibleRow, finish_denied_tool_status,
    finish_executed_tool_status, start_tool_visible_lifecycle,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_text::strip_terminal_controls;
use trogonai_harness_types::{ToolCallId, ToolLifecycleId, ToolResultMemory, TurnId};

use super::*;
use crate::agent_turn::feedback::TurnFeedback;
use crate::agent_turn::tests::host_definition;
use crate::rendering::Rendering;
use crate::wit_tool;

fn plain(text: &str) -> String {
    String::from_utf8_lossy(&strip_terminal_controls(text.as_bytes())).into_owned()
}

fn call(name: &str, arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call").expect("call"),
        ToolName::new(name).expect("tool"),
        arguments.to_owned(),
    )
}

fn mutation(kind: wit_tool::FileMutation) -> wit_tool::Definition {
    wit_tool::Definition {
        file_mutation: Some(kind),
        ..host_definition(
            "change",
            wit_tool::PermissionTarget::PathExisting,
            wit_tool::ActivityKind::Read,
        )
    }
}

fn command() -> wit_tool::Definition {
    host_definition(
        "workspace_execute",
        wit_tool::PermissionTarget::CommandCwd,
        wit_tool::ActivityKind::Command,
    )
}

fn registry(definition: &wit_tool::Definition) -> Registry {
    crate::agent_turn::registry(std::slice::from_ref(definition), &Rc::default()).expect("registry")
}

struct Screen {
    rendering: RefCell<Rendering>,
    clock: FixedClock,
}

impl Screen {
    fn new() -> Self {
        let mut rendering = Rendering::default();
        rendering.initialize(40, 100, "test").expect("rendering");
        let clock = FixedClock::new();
        rendering.begin_turn(TurnId::new(1), crate::rendering::feedback::now(&clock));
        Self {
            rendering: RefCell::new(rendering),
            clock,
        }
    }

    fn feedback(&self) -> TurnFeedback<'_> {
        TurnFeedback::new(&self.rendering, &self.clock, CancelToken::new(), Arc::default())
    }

    fn row(&self) -> String {
        let rendering = self.rendering.borrow();
        let record = rendering.transcript.tool_activity_record(&id()).expect("row");
        plain(&String::from_utf8_lossy(
            rendering
                .transcript
                .tool_status_entry_label(record.entry.get())
                .expect("label"),
        ))
    }

    fn outputs(&self) -> usize {
        self.rendering
            .borrow()
            .transcript
            .store
            .command
            .command_output_blocks
            .len()
    }
}

fn id() -> ToolLifecycleId {
    ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("call").expect("call"))
}

fn rows<'a>(
    feedback: &'a TurnFeedback<'a>,
    describer: &'a Describer<'a>,
    registry: &'a Registry,
    markers: &'a DiffMarkerStyles,
) -> StatusRowContext<'a> {
    StatusRowContext {
        sink: feedback,
        describer,
        registry,
        turn: TurnId::new(1),
        advertised_dynamic_tool_names: &[],
        diff_markers: markers,
        subagent_status_renderer: None,
    }
}

fn finish(rows: &StatusRowContext<'_>, call: &ToolCall, execution: &ToolExecutionResult) {
    finish_executed_tool_status(
        rows,
        call,
        VisibleRow::Open,
        None,
        ExecutedRow {
            result: execution,
            safe_result: &execution.model_output,
            result_memory: ToolResultMemory::inline(execution.model_output.len(), execution.model_output.len(), false),
            diff_entry: None,
        },
    )
    .expect("finish");
}

#[test]
fn declared_file_changes_are_named_for_what_they_change() {
    for (kind, activity, running, completed, arguments, target) in [
        (
            wit_tool::FileMutation::Write,
            ToolActivityKind::Write,
            "Writing",
            "Wrote",
            r#"{"path":"a.txt","content":"x"}"#,
            "a.txt",
        ),
        (
            wit_tool::FileMutation::Edit,
            ToolActivityKind::Edit,
            "Editing",
            "Edited",
            r#"{"path":"a.txt"}"#,
            "a.txt",
        ),
        (
            wit_tool::FileMutation::CreateDirectory,
            ToolActivityKind::Write,
            "Creating",
            "Created",
            r#"{"path":"dir"}"#,
            "dir",
        ),
        (
            wit_tool::FileMutation::Remove,
            ToolActivityKind::Write,
            "Deleting",
            "Deleted",
            r#"{"path":"a.txt"}"#,
            "a.txt",
        ),
        (
            wit_tool::FileMutation::Rename,
            ToolActivityKind::Write,
            "Renaming",
            "Renamed",
            r#"{"old_path":"a.txt","new_path":"b.txt"}"#,
            "a.txt",
        ),
        (
            wit_tool::FileMutation::Copy,
            ToolActivityKind::Write,
            "Copying",
            "Copied",
            r#"{"source":"a.txt","destination":"b.txt"}"#,
            "a.txt",
        ),
    ] {
        let definition = mutation(kind);
        let registry = registry(&definition);
        let call = call("change", arguments);
        let describer = Describer::new(&registry, "/workspace");

        assert_eq!(registry.activity_kind_for_call(&call), activity);
        let started =
            started_line(&registry, &definition, &call).unwrap_or_else(|| describer.describe(&call, None, &[]));
        assert_eq!(plain(&started), format!("● {running} {target}"));
        assert_eq!(
            plain(&describer.describe_completed(&call, None, &[])),
            format!("● {completed} {target}")
        );
    }
}

#[test]
fn a_command_claims_to_run_only_once_it_is_allowed() {
    let definition = command();
    let registry = registry(&definition);
    let call = call("workspace_execute", r#"{"command":"ls -la"}"#);
    let describer = Describer::new(&registry, "/workspace");
    let markers = DiffMarkerStyles::default();
    let screen = Screen::new();
    let feedback = screen.feedback();
    let rows = rows(&feedback, &describer, &registry, &markers);

    start_tool_visible_lifecycle(&rows, None, &call, None).expect("open");
    assert!(screen.row().contains("Preparing command"), "{}", screen.row());
    assert!(!screen.row().contains("Running"), "{}", screen.row());

    feedback.started(&id(), started_line(&registry, &definition, &call).expect("started"));
    assert!(screen.row().contains("Running ls -la"), "{}", screen.row());

    let execution = ToolExecutionResult::success("listing\n[exit code: 0]");
    assert!(produced_command_output(&execution));
    feedback.ran_command(id());
    finish(&rows, &call, &execution);
    assert!(screen.row().contains("Ran ls -la"), "{}", screen.row());
    assert_eq!(screen.outputs(), 1);
}

#[test]
fn a_denied_command_never_claims_execution() {
    let registry = registry(&command());
    let call = call("workspace_execute", r#"{"command":"rm -rf build"}"#);
    let describer = Describer::new(&registry, "/workspace");
    let markers = DiffMarkerStyles::default();

    let screen = Screen::new();
    let feedback = screen.feedback();
    let rows_denied = rows(&feedback, &describer, &registry, &markers);
    start_tool_visible_lifecycle(&rows_denied, None, &call, None).expect("open");
    finish_denied_tool_status(
        &rows_denied,
        &call,
        VisibleRow::Open,
        None,
        &DeniedStatusLabel::Denied("Denied".to_owned()),
    )
    .expect("deny");
    let row = screen.row();
    assert!(row.contains("Denied rm -rf build"), "{row}");
    assert!(!row.contains("Ran") && !row.contains("Running"), "{row}");
    assert_eq!(screen.outputs(), 0);

    let screen = Screen::new();
    let feedback = screen.feedback();
    let rows_refused = rows(&feedback, &describer, &registry, &markers);
    start_tool_visible_lifecycle(&rows_refused, None, &call, None).expect("open");
    let refused = ToolExecutionResult::denied("The host denied `workspace_execute`.");
    assert!(!produced_command_output(&refused));
    finish(&rows_refused, &call, &refused);
    let row = screen.row();
    assert!(row.contains("Denied"), "{row}");
    assert!(!row.contains("Ran"), "{row}");
    assert_eq!(screen.outputs(), 0);

    let invalid = ToolExecutionResult {
        failure_kind: ToolFailureKind::Preflight,
        ..ToolExecutionResult::failure("invalid")
    };
    assert!(!produced_command_output(&invalid));
}

#[test]
fn command_labels_are_masked_and_bounded() {
    let registry = registry(&command());
    let describer = Describer::new(&registry, "/workspace");
    let arguments = serde_json::json!({ "command": format!("API_KEY=abcdefghijklmnop {}", "x".repeat(500)) });
    let label = plain(&describer.describe_completed(&call("workspace_execute", &arguments.to_string()), None, &[]));
    assert!(!label.contains("abcdefghijklmnop"), "{label}");
    assert!(label.len() <= MAX_LABEL_BYTES + 16, "{label}");
}
