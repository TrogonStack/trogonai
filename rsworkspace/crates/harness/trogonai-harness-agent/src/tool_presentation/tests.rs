use std::cell::RefCell;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::mutation::{
    FileIdentity, FileKind, FileTargetDisposition, MutationInput, PathSpan, PermissionTargetKind,
    PolicyEvaluatedFileTargets, ResolvedFileMutationTargets, ResolvedPermissionTarget, TraversalAnchor,
    TraversalDirectory, TraversalScope, TraversalState,
};
use trogonai_harness_contracts::{
    CallPresentation, FileMutationTool, PermissionTarget, Tool, ToolContext, ToolError, ToolRisk, ToolSpec,
};
use trogonai_harness_host::trace::{CapturingTraceSink, ScopeFilter, Tracer};
use trogonai_harness_permissions::authorize_prepared;
use trogonai_harness_tooling::mutation::FileExecutionAuthorization;
use trogonai_harness_types::web::FetchedUrl;

use super::*;

/// A tool that is nothing but how a surface draws it.
struct Described {
    spec: ToolSpec,
    presentation: CallPresentation,
    provider_executed: bool,
}

impl Described {
    fn registered(name: &str, activity_kind: ToolActivityKind, action_label: &'static str) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: spec(name),
            presentation: CallPresentation::new(activity_kind).labelled(action_label, "Finished"),
            provider_executed: false,
        })
    }

    fn at_provider(name: &str) -> Arc<dyn Tool> {
        Arc::new(Self {
            spec: spec(name),
            presentation: CallPresentation::new(ToolActivityKind::Read).labelled("Searching", "Searched"),
            provider_executed: true,
        })
    }
}

#[async_trait(?Send)]
impl Tool for Described {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, ToolError> {
        Ok(trogonai_harness_contracts::ToolOutcome::text(""))
    }

    fn is_provider_executed(&self) -> bool {
        self.provider_executed
    }

    fn presentation(&self) -> CallPresentation {
        self.presentation.clone()
    }

    fn file_mutation(&self) -> Option<&dyn FileMutationTool> {
        matches!(
            self.presentation.activity_kind,
            ToolActivityKind::Write | ToolActivityKind::Edit
        )
        .then_some(self as &dyn FileMutationTool)
    }
}

impl FileMutationTool for Described {
    fn mutation_input(&self, arguments: &serde_json::Value) -> Result<MutationInput, ToolError> {
        Ok(MutationInput::Write {
            path: arguments
                .get("path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            content: String::new(),
        })
    }
}

/// Everything published, and whichever kind of event refuses to be.
#[derive(Default)]
struct Capture {
    events: RefCell<Vec<ToolLifecycleEvent>>,
    fail_provisional: bool,
    fail_progress: bool,
    fail_terminal: bool,
}

impl Capture {
    fn events(&self) -> Vec<ToolLifecycleEvent> {
        self.events.borrow().clone()
    }

    fn count(&self) -> usize {
        self.events.borrow().len()
    }
}

impl ToolLifecycleSink for Capture {
    fn push(&self, event: ToolLifecycleEvent) -> Result<(), LifecycleDeliveryFailedError> {
        let refused = match event {
            ToolLifecycleEvent::Provisional(_) => self.fail_provisional,
            ToolLifecycleEvent::Progress { .. } => self.fail_progress,
            ToolLifecycleEvent::Terminal(_) => self.fail_terminal,
            _ => false,
        };
        if refused {
            return Err(LifecycleDeliveryFailedError);
        }
        self.events.borrow_mut().push(event);
        Ok(())
    }
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec {
        name: tool(name),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::ToolName,
        risk: ToolRisk::ReadOnly,
        permission_category: None,
    }
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a static tool name")
}

fn call(id: &str, name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        tool(name),
        "{}".to_owned(),
    )
}

fn call_id(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("a static call id")
}

fn registry() -> Registry {
    let mut registry = Registry::new();
    for one in [
        Described::registered("read_file", ToolActivityKind::Read, "Reading"),
        Described::registered("list_files", ToolActivityKind::List, "Listing"),
        Described::registered("write_file", ToolActivityKind::Write, "Writing"),
        Described::registered("edit_file", ToolActivityKind::Edit, "Editing"),
        Described::registered("ask_user_question", ToolActivityKind::Ask, "Asking"),
        Described::registered("terminal", ToolActivityKind::Command, "Running"),
        Described::at_provider("web_search"),
    ] {
        registry.register(one).expect("distinct names");
    }
    registry
}

fn eligible_action_label(registry: &Registry, tool_name: &str) -> String {
    match ProvisionalToolStatuses::preflight(registry, tool_name) {
        Some(StartPreflight::Eligible { action_label, .. }) => action_label,
        other => panic!("{tool_name} is not eligible for a provisional row: {other:?}"),
    }
}

fn progress_text(event: &ToolLifecycleEvent) -> &str {
    match event {
        ToolLifecycleEvent::Progress { text, .. } => text,
        other => panic!("expected a progress line, got {other:?}"),
    }
}

fn terminal(event: &ToolLifecycleEvent) -> &FinishedTool {
    match event {
        ToolLifecycleEvent::Terminal(finished) => finished,
        other => panic!("expected an ending, got {other:?}"),
    }
}

#[test]
fn a_tool_nobody_registered_is_not_the_same_as_one_that_opens_no_row() {
    let registry = registry();

    assert_eq!(ProvisionalToolStatuses::preflight(&registry, "unknown_tool"), None);
    for name in ["ask_user_question", "write_file", "edit_file"] {
        assert_eq!(
            ProvisionalToolStatuses::preflight(&registry, name),
            Some(StartPreflight::Ineligible),
            "{name}"
        );
    }
    assert_eq!(eligible_action_label(&registry, "read_file"), "Reading");
    for name in ["perplexity_search", "parallel_search"] {
        assert_eq!(eligible_action_label(&registry, name), "Searching", "{name}");
    }
}

#[test]
fn a_shell_call_opens_the_row_the_terminal_tool_would_have() {
    let registry = registry();

    assert_eq!(
        ProvisionalToolStatuses::preflight(&registry, "run_command"),
        Some(StartPreflight::Eligible {
            action_label: "Running".to_owned(),
            activity_kind: ToolActivityKind::Command,
        })
    );
}

#[test]
fn only_a_tool_the_provider_owns_may_already_have_run() {
    let registry = registry();

    assert!(!stream_start_may_have_executed_at_provider(&registry, "read_file"));
    assert!(stream_start_may_have_executed_at_provider(&registry, "web_search"));
    for name in ["perplexity_search", "parallel_search"] {
        assert!(stream_start_may_have_executed_at_provider(&registry, name), "{name}");
    }
}

#[test]
fn what_a_row_draws_comes_from_the_registry_it_was_given() {
    let mut registry = Registry::new();
    registry
        .register(Described::registered(
            "custom_activity",
            ToolActivityKind::Open,
            "Custom activity",
        ))
        .expect("a distinct name");

    assert_eq!(
        ProvisionalToolStatuses::preflight(&registry, "custom_activity"),
        Some(StartPreflight::Eligible {
            action_label: "Custom activity".to_owned(),
            activity_kind: ToolActivityKind::Open,
        })
    );
    assert_eq!(
        activity_kind(&registry, &tool("custom_activity")),
        ToolActivityKind::Open
    );
    assert_eq!(
        activity_kind_for_call(&registry, &call("r-search", "perplexity_search")),
        ToolActivityKind::Read
    );
}

#[test]
fn steps_of_one_turn_draw_their_tools_together_until_the_model_says_something() {
    let first = presentation_group_for_step(None, TurnId::new(7), StepId::new(11));
    assert_eq!(first, ToolPresentationGroupId::new(TurnId::new(7), StepId::new(11)));

    let first_transition = transition_presentation_group(
        None,
        Some(first),
        TurnId::new(7),
        StepId::new(11),
        ToolPresentationGroupObservation {
            has_visible_tool_calls: true,
            ..ToolPresentationGroupObservation::default()
        },
    );
    let inherited = presentation_group_for_step(first_transition.active_group, TurnId::new(7), StepId::new(12));
    assert_eq!(inherited, first);

    let visible = transition_presentation_group(
        first_transition.active_group,
        Some(inherited),
        TurnId::new(7),
        StepId::new(12),
        ToolPresentationGroupObservation {
            has_visible_tool_calls: true,
            has_visible_text: true,
            ..ToolPresentationGroupObservation::default()
        },
    );
    assert_eq!(
        visible.tool_group,
        Some(ToolPresentationGroupId::new(TurnId::new(7), StepId::new(12)))
    );
    assert_eq!(visible.active_group, visible.tool_group);
}

#[test]
fn prose_after_a_tool_closes_the_block_the_next_step_would_have_joined() {
    let current = ToolPresentationGroupId::new(TurnId::new(7), StepId::new(11));

    let transition = transition_presentation_group(
        Some(current),
        Some(current),
        TurnId::new(7),
        StepId::new(11),
        ToolPresentationGroupObservation {
            has_visible_tool_calls: true,
            has_visible_text: true,
            saw_tool_start: true,
            saw_visible_text_after_tool_start: true,
        },
    );

    assert_eq!(transition.tool_group, Some(current));
    assert_eq!(transition.active_group, None);
}

#[test]
fn a_row_says_what_the_call_is_about_when_the_arguments_have_said_so() {
    let registry = registry();
    let capture = Capture::default();
    let tracer = Tracer::disabled();
    let mut statuses = ProvisionalToolStatuses::new();

    statuses
        .publish(
            &capture,
            &tracer,
            TurnId::new(7),
            ProvisionalRow {
                tool_id: "r-read",
                tool_name: &tool("read_file"),
                activity_kind: activity_kind(&registry, &tool("read_file")),
                action_label: &eligible_action_label(&registry, "read_file"),
                label_value: Some("src/main.zig"),
            },
        )
        .expect("the row publishes");
    statuses
        .publish(
            &capture,
            &tracer,
            TurnId::new(7),
            ProvisionalRow {
                tool_id: "list_1",
                tool_name: &tool("list_files"),
                activity_kind: activity_kind(&registry, &tool("list_files")),
                action_label: &eligible_action_label(&registry, "list_files"),
                label_value: None,
            },
        )
        .expect("the row publishes");

    let events = capture.events();
    assert_eq!(events.len(), 4);
    let ToolLifecycleEvent::Provisional(opened) = &events[0] else {
        panic!("expected a provisional row, got {:?}", events[0]);
    };
    assert_eq!(opened.id.turn, TurnId::new(7));
    assert_eq!(opened.id.call, call_id("r-read"));
    assert_eq!(opened.tool_name, Some(tool("read_file")));
    assert_eq!(opened.activity_kind, ToolActivityKind::Read);
    assert_eq!(
        progress_text(&events[1]),
        "● Reading\x1b[0m \x1b[38;5;245msrc/main.zig\x1b[0m"
    );
    assert_eq!(progress_text(&events[3]), "● Listing\x1b[0m");
}

#[test]
fn a_shell_call_with_nothing_to_show_yet_says_it_is_getting_ready() {
    let registry = registry();
    let capture = Capture::default();
    let mut statuses = ProvisionalToolStatuses::new();

    statuses
        .publish(
            &capture,
            &Tracer::disabled(),
            TurnId::new(7),
            ProvisionalRow {
                tool_id: "command_provisional",
                tool_name: &tool("run_command"),
                activity_kind: ToolActivityKind::Command,
                action_label: &eligible_action_label(&registry, "run_command"),
                label_value: None,
            },
        )
        .expect("the row publishes");

    let events = capture.events();
    assert_eq!(events.len(), 2);
    assert_eq!(progress_text(&events[1]), "● Preparing command\x1b[0m");
}

#[test]
fn a_call_with_no_identity_opens_no_row_at_all() {
    let capture = Capture::default();
    let mut statuses = ProvisionalToolStatuses::new();

    statuses
        .publish(
            &capture,
            &Tracer::disabled(),
            TurnId::new(7),
            ProvisionalRow {
                tool_id: "",
                tool_name: &tool("read_file"),
                activity_kind: ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("a missing identity is not a failure to publish");

    assert_eq!(capture.count(), 0);
}

#[test]
fn a_stopped_turn_closes_every_row_by_the_last_thing_it_said_about_it() {
    let capture = Capture::default();
    let tracer = Tracer::disabled();
    let mut statuses = ProvisionalToolStatuses::new();
    let open = |statuses: &mut ProvisionalToolStatuses, id, name, label| {
        statuses
            .publish(
                &capture,
                &tracer,
                TurnId::new(9),
                ProvisionalRow {
                    tool_id: id,
                    tool_name: &tool(name),
                    activity_kind: ToolActivityKind::Read,
                    action_label: "Reading",
                    label_value: label,
                },
            )
            .expect("the row publishes");
    };

    open(&mut statuses, "r-read", "read_file", None);
    open(&mut statuses, "r-read", "read_file", Some("src/main.zig"));
    open(&mut statuses, "r-command", "run_command", None);
    statuses
        .finish_tracked_cancelled(&capture, &registry(), TurnId::new(9))
        .expect("the endings publish");

    let events = capture.events();
    let endings: Vec<&FinishedTool> = events
        .iter()
        .filter(|event| matches!(event, ToolLifecycleEvent::Terminal(_)))
        .map(terminal)
        .collect();
    assert_eq!(endings.len(), 2);
    for ending in &endings {
        assert_eq!(ending.outcome.kind, ToolOutcomeKind::Cancelled);
        let expected = match ending.id.call.as_str() {
            "r-read" => "Cancelled src/main.zig",
            "r-command" => "Cancelled tool call",
            other => panic!("unexpected call {other}"),
        };
        assert_eq!(ending.outcome.summary, expected);
    }

    let settled = capture.count();
    statuses
        .finish_tracked_cancelled(&capture, &registry(), TurnId::new(9))
        .expect("there is nothing left to close");
    assert_eq!(capture.count(), settled);
}

#[test]
fn a_row_nobody_could_open_leaves_nothing_tracked() {
    let capture = Capture {
        fail_provisional: true,
        ..Capture::default()
    };
    let mut statuses = ProvisionalToolStatuses::new();

    let published = statuses.publish(
        &capture,
        &Tracer::disabled(),
        TurnId::new(1),
        ProvisionalRow {
            tool_id: "r-read",
            tool_name: &tool("read_file"),
            activity_kind: ToolActivityKind::Read,
            action_label: "Reading",
            label_value: None,
        },
    );

    assert_eq!(published, Err(LifecycleDeliveryFailedError));
    assert!(!statuses.has(&call_id("r-read")));
    assert_eq!(capture.count(), 0);
}

#[test]
fn a_row_that_opened_stands_even_when_nothing_more_can_be_said_about_it() {
    let capture = Capture {
        fail_progress: true,
        ..Capture::default()
    };
    let mut statuses = ProvisionalToolStatuses::new();

    statuses
        .publish(
            &capture,
            &Tracer::disabled(),
            TurnId::new(1),
            ProvisionalRow {
                tool_id: "r-read",
                tool_name: &tool("read_file"),
                activity_kind: ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("the row publishes");

    assert!(statuses.has(&call_id("r-read")));
    assert_eq!(capture.count(), 1);
    assert!(matches!(capture.events()[0], ToolLifecycleEvent::Provisional(_)));
}

#[test]
fn a_row_left_open_by_a_failed_ending_can_still_be_closed_later() {
    let capture = Capture {
        fail_terminal: true,
        ..Capture::default()
    };
    let mut statuses = ProvisionalToolStatuses::new();
    statuses
        .publish(
            &capture,
            &Tracer::disabled(),
            TurnId::new(1),
            ProvisionalRow {
                tool_id: "r-read",
                tool_name: &tool("read_file"),
                activity_kind: ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("the row publishes");

    assert_eq!(
        statuses.finish_tracked_cancelled(&capture, &registry(), TurnId::new(1)),
        Err(LifecycleDeliveryFailedError)
    );

    assert!(statuses.has(&call_id("r-read")));
    assert!(!statuses.has_terminal(&call_id("r-read")));
}

#[test]
fn an_interrupted_stream_closes_only_the_rows_nothing_can_account_for() {
    let registry = registry();
    let capture = Capture::default();
    let tracer = Tracer::disabled();
    let mut statuses = ProvisionalToolStatuses::new();
    for (id, name) in [
        ("kept_1", "read_file"),
        ("r-provider", "web_search"),
        ("lost_1", "read_file"),
    ] {
        statuses
            .publish(
                &capture,
                &tracer,
                TurnId::new(4),
                ProvisionalRow {
                    tool_id: id,
                    tool_name: &tool(name),
                    activity_kind: ToolActivityKind::Read,
                    action_label: "Reading",
                    label_value: None,
                },
            )
            .expect("the row publishes");
    }

    statuses
        .finish_unmatched_recovery_starts(&capture, &registry, TurnId::new(4), &[call("kept_1", "read_file")])
        .expect("the endings publish");

    let events = capture.events();
    let endings: Vec<&FinishedTool> = events
        .iter()
        .filter(|event| matches!(event, ToolLifecycleEvent::Terminal(_)))
        .map(terminal)
        .collect();
    assert_eq!(endings.len(), 1);
    assert_eq!(endings[0].id.call, call_id("lost_1"));
    assert_eq!(endings[0].outcome.kind, ToolOutcomeKind::Failed);
    assert_eq!(
        endings[0].outcome.summary,
        "Connection interrupted before tool call ran"
    );
    assert!(statuses.has(&call_id("kept_1")));
    assert!(statuses.has(&call_id("r-provider")));
}

#[test]
fn a_call_renamed_mid_stream_is_still_found_under_the_name_it_opened_with() {
    let capture = Capture::default();
    let mut statuses = ProvisionalToolStatuses::new();
    statuses
        .publish(
            &capture,
            &Tracer::disabled(),
            TurnId::new(2),
            ProvisionalRow {
                tool_id: "provisional_read",
                tool_name: &tool("read_file"),
                activity_kind: ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("the row publishes");

    let renamed = call("final_read", "read_file").announced_as(call_id("provisional_read"));
    assert_eq!(statuses.visible_id(&renamed), Some(&call_id("provisional_read")));

    let untracked = call("final_read", "read_file");
    assert_eq!(statuses.visible_id(&untracked), None);
}

#[test]
fn only_a_provider_call_trogonai_could_not_read_back_is_closed_as_malformed() {
    let capture = Capture::default();
    let tracer = Tracer::disabled();
    let mut statuses = ProvisionalToolStatuses::new();
    for id in ["r-local", "r-provider", "provider_2"] {
        statuses
            .publish(
                &capture,
                &tracer,
                TurnId::new(3),
                ProvisionalRow {
                    tool_id: id,
                    tool_name: &tool("read_file"),
                    activity_kind: ToolActivityKind::Read,
                    action_label: "Reading",
                    label_value: None,
                },
            )
            .expect("the row publishes");
    }
    let mut malformed_local = call("r-local", "read_file");
    malformed_local.arguments_json = "{".to_owned();
    let mut malformed_provider = ToolCall::provider_executed(
        call_id("r-provider"),
        tool("read_file"),
        "{".to_owned(),
        "already read".to_owned(),
    );
    malformed_provider.provisional_id = None;
    let whole_provider = ToolCall::provider_executed(
        call_id("provider_2"),
        tool("read_file"),
        "{}".to_owned(),
        "already read".to_owned(),
    );

    statuses
        .finish_malformed_provider_tool_arguments(
            &capture,
            &registry(),
            TurnId::new(3),
            &[malformed_local, malformed_provider, whole_provider],
        )
        .expect("the endings publish");

    let events = capture.events();
    let endings: Vec<&FinishedTool> = events
        .iter()
        .filter(|event| matches!(event, ToolLifecycleEvent::Terminal(_)))
        .map(terminal)
        .collect();
    assert_eq!(endings.len(), 1);
    assert_eq!(endings[0].id.call, call_id("r-provider"));
    assert_eq!(endings[0].outcome.summary, "tool call failed: invalid JSON arguments");
}

const MUTATION_PATH: &str = "/workspace/parent/note.txt";

fn directory(inode: u64) -> FileIdentity {
    FileIdentity {
        birth: trogonai_harness_types::FileBirth::Unreported,
        device: 1,
        inode,
        kind: FileKind::Directory,
    }
}

/// The proof for [`MUTATION_PATH`], every target allowed.
fn proof() -> PolicyEvaluatedFileTargets {
    let anchor = TraversalAnchor {
        scope: TraversalScope::Workspace,
        path_end: "/workspace".len(),
        identity: directory(10),
        relative_components: vec![
            PathSpan {
                start: "/workspace/".len(),
                end: "/workspace/parent".len(),
            },
            PathSpan {
                start: "/workspace/parent/".len(),
                end: MUTATION_PATH.len(),
            },
        ],
    };
    let traversal = vec![TraversalDirectory {
        component_index: 0,
        path_end: "/workspace/parent".len(),
        state: TraversalState::Existing(directory(11)),
    }];
    let items = vec![
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Target,
            disposition: FileTargetDisposition::TargetEntry,
            path_end: MUTATION_PATH.len(),
            expected_identity: None,
        },
        ResolvedPermissionTarget {
            kind: PermissionTargetKind::Parent,
            disposition: FileTargetDisposition::ExistingParent,
            path_end: "/workspace/parent".len(),
            expected_identity: Some(directory(11)),
        },
    ];
    authorize_prepared(
        ResolvedFileMutationTargets::new(MUTATION_PATH, anchor, traversal, items)
            .expect("the proof describes the path it names"),
    )
}

fn authority_for(path: &str) -> ToolExecutionAuthority<'static> {
    ToolExecutionAuthority::FileMutation(Box::new(FileExecutionAuthorization::new(
        MutationInput::Write {
            path: path.to_owned(),
            content: "after\n".to_owned(),
        },
        proof(),
    )))
}

fn failed(model_output: &str, detail: Option<&str>) -> ToolExecutionResult {
    ToolExecutionResult {
        status_detail: detail.map(str::to_owned),
        ..ToolExecutionResult::failure(model_output)
    }
}

#[test]
fn a_change_that_is_only_authorized_shows_the_path_the_model_sent_made_safe() {
    let authority = authority_for("/workspace/pa\x1b[31mrent/note.txt");

    let shown = file_mutation_display_path(&authority).expect("a mutation names a file");

    assert!(!shown.contains('\x1b'), "the row is a line on a terminal");
    assert!(shown.starts_with("/workspace/pa"));
    assert!(shown.ends_with("rent/note.txt"));
}

#[test]
fn a_call_that_changes_no_file_has_no_path_to_show() {
    assert!(file_mutation_display_path(&ToolExecutionAuthority::Ordinary).is_none());
}

#[test]
fn a_preflight_failure_says_what_went_wrong_rather_than_that_something_did() {
    let call = call("edit", "edit_file");
    let output = "edit_file failed: old_string not found in file";

    let result = failed(output, Some("preflight failed"));

    let detail = failure_status_detail(&call, &result, output, &[], true);

    assert_eq!(detail.as_deref(), Some("old_string not found in file"));
}

#[test]
fn a_cause_that_runs_past_one_line_stays_out_of_a_one_line_row() {
    let call = call("edit", "edit_file");
    let output = "edit_file failed: old_string not found\nin file";

    let result = failed(output, Some("preflight failed"));

    let detail = failure_status_detail(&call, &result, output, &[], true);

    assert_eq!(detail.as_deref(), Some("preflight failed"));
}

#[test]
fn a_detail_from_a_tool_that_changes_no_file_is_left_as_it_was_written() {
    let call = call("read", "read_file");
    let output = "read_file failed: no such file";

    let result = failed(output, Some("preflight failed"));

    let detail = failure_status_detail(&call, &result, output, &[], false);

    assert_eq!(detail.as_deref(), Some("preflight failed"));
}

#[test]
fn a_dynamic_tools_failure_is_taken_out_of_the_envelope_nothing_else_reads() {
    let call = call("plain_failure", "mcp_plain_getThreads");
    let output = concat!(
        r#"{"server":"plain","tool":"mcp_plain_getThreads","result":{"resultType":"complete","#,
        r#""isError":true,"content":[{"type":"text","text":"Invalid input: labels require at "#,
        "least one item\\nretry rejected\"}]}}",
    );

    let result = failed(output, None);

    let detail = failure_status_detail(&call, &result, output, &[tool("mcp_plain_getThreads")], false);

    assert_eq!(
        detail.as_deref(),
        Some("Invalid input: labels require at least one item retry rejected")
    );
}

#[test]
fn an_envelope_with_a_message_and_no_content_still_says_what_it_says() {
    let call = call("plain_failure", "mcp_plain_getThreads");
    let output = r#"{"error":{"code":-32000,"message":"upstream refused the request"}}"#;

    let result = failed(output, None);

    let detail = failure_status_detail(&call, &result, output, &[tool("mcp_plain_getThreads")], false);

    assert_eq!(detail.as_deref(), Some("upstream refused the request"));
}

#[test]
fn a_dynamic_failure_that_is_not_an_envelope_speaks_for_itself() {
    let call = call("plain_failure", "mcp_plain_getThreads");
    let output = "the server closed the connection";

    let result = failed(output, None);

    let detail = failure_status_detail(&call, &result, output, &[tool("mcp_plain_getThreads")], false);

    assert_eq!(detail.as_deref(), Some("the server closed the connection"));
}

#[test]
fn a_builtin_failure_with_nothing_to_add_adds_nothing() {
    let call = call("read", "read_file");
    let output = "read_file failed";

    let result = failed(output, None);

    assert!(
        failure_status_detail(&call, &result, output, &[], false).is_none(),
        "a row that repeats the model's own words twice is one line wasted"
    );
}

#[test]
fn only_a_capture_trogonai_wrote_itself_is_offered_as_something_to_open() {
    let combined = r#"{"kind":"foreground","output_file":"/tmp/trogonai-command-combined.log"}"#;
    assert_eq!(
        command_artifact_handle(Some(combined)).as_deref(),
        Some("trogonai-command-combined.log")
    );

    for other in [
        r#"{"kind":"foreground","output_file":"/tmp/trogonai-command-run.stdout.log"}"#,
        r#"{"kind":"foreground","output_file":"/tmp/trogonai-command-run.stderr.log"}"#,
        r#"{"kind":"foreground","output_file":"/tmp/some-other-tool.log"}"#,
        r#"{"kind":"background","output_file":"/tmp/trogonai-command-combined.log"}"#,
        r#"{"kind":"foreground"}"#,
    ] {
        assert!(
            command_artifact_handle(Some(other)).is_none(),
            "{other} is not a capture this row can offer"
        );
    }
}

#[test]
fn a_command_record_nothing_can_read_costs_the_row_nothing() {
    assert!(command_artifact_handle(Some("{")).is_none());
    assert!(command_artifact_handle(None).is_none());
}

#[test]
fn a_finished_search_says_how_many_went_out_and_how_long_they_took() {
    let line = format_web_search_completion(
        "Searched current news",
        WebSearchCompletion {
            searches: 2,
            duration: Duration::from_millis(17),
        },
    );

    assert!(line.contains("2 searches"));
    assert!(line.contains("17ms"));

    let single = format_web_search_completion(
        "Searched current news",
        WebSearchCompletion {
            searches: 1,
            duration: Duration::from_millis(17),
        },
    );

    assert!(single.contains("1 search |"));
}

#[test]
fn a_finished_fetch_says_what_it_got_and_whether_it_was_kept() {
    let line = format_web_fetch_completion(
        "Fetched example.test",
        &WebFetchCompletion {
            url: FetchedUrl::new("https://example.test/page"),
            bytes: 2048,
            status: Some(200),
            duration: Duration::from_millis(31),
            cache_hit: false,
            artifact_state: WebFetchArtifactState::Stored,
        },
    );

    assert!(line.contains("https://example.test/page"));
    assert!(line.contains("2048 bytes"));
    assert!(line.contains("HTTP 200"));
    assert!(line.contains("31ms"));
    assert!(line.contains("fetched"));
    assert!(line.contains("artifact stored"));
}

#[test]
fn a_fetch_that_never_got_an_answer_does_not_invent_a_status() {
    let line = format_web_fetch_completion(
        "Fetched example.test",
        &WebFetchCompletion {
            url: FetchedUrl::new("https://example.test/page"),
            bytes: 0,
            status: None,
            duration: Duration::from_millis(9),
            cache_hit: true,
            artifact_state: WebFetchArtifactState::Unavailable,
        },
    );

    assert!(!line.contains("HTTP"), "no server sent a status here");
    assert!(line.contains("9ms"));
    assert!(line.contains("cache hit"));
    assert!(line.contains("artifact unavailable"));
}

#[test]
fn a_surface_that_colours_changes_its_own_way_gets_its_own_colours() {
    let styles = DiffMarkerStyles {
        added: "[G]".to_owned(),
        removed: "[R]".to_owned(),
    };

    let coloured = format_tool_status_with_stats("Edited x", 3, 1, &styles);
    assert!(coloured.contains("[G]+3"));
    assert!(coloured.contains("[R]-1"));

    let neutral = format_tool_status_with_stats("Edited x", 3, 1, &DiffMarkerStyles::default());
    assert!(neutral.contains("\x1b[38;5;252m+3"));
    assert!(neutral.contains("\x1b[38;5;252m-1"));
}

#[test]
fn a_row_for_a_change_that_changed_nothing_says_nothing_about_size() {
    assert_eq!(
        format_tool_status_with_stats("Edited x", 0, 0, &DiffMarkerStyles::default()),
        "Edited x"
    );
    assert!(format_tool_status_with_stats("Edited x", 0, 2, &DiffMarkerStyles::default()).ends_with("-2\x1b[0m"));
    assert!(format_tool_status_with_stats("Edited x", 2, 0, &DiffMarkerStyles::default()).ends_with("+2\x1b[0m"));
}

/// A describer that says exactly which of its three questions was asked.
struct Words;

impl ToolActionDescriber for Words {
    fn describe(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("doing {} {}", call.name.as_str(), file_display_path.unwrap_or("-"))
    }

    fn describe_completed(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("did {} {}", call.name.as_str(), file_display_path.unwrap_or("-"))
    }

    fn describe_denied(
        &self,
        call: &ToolCall,
        file_display_path: Option<&str>,
        label: &str,
        _advertised_dynamic_tool_names: &[ToolName],
    ) -> String {
        format!("{label} {} {}", call.name.as_str(), file_display_path.unwrap_or("-"))
    }
}

const ROW_TURN: TurnId = TurnId::new(3);

fn row_context<'turn>(
    sink: &'turn Capture,
    registry: &'turn Registry,
    markers: &'turn DiffMarkerStyles,
) -> StatusRowContext<'turn> {
    StatusRowContext {
        sink,
        describer: &Words,
        registry,
        turn: ROW_TURN,
        advertised_dynamic_tool_names: &[],
        diff_markers: markers,
        subagent_status_renderer: None,
    }
}

fn open_row(statuses: &mut ProvisionalToolStatuses, sink: &Capture, id: &str, name: &str) {
    statuses
        .publish(
            sink,
            &Tracer::disabled(),
            ROW_TURN,
            ProvisionalRow {
                tool_id: id,
                tool_name: &tool(name),
                activity_kind: ToolActivityKind::Read,
                action_label: "Reading",
                label_value: None,
            },
        )
        .expect("a sink that accepts everything");
}

fn last_terminal(sink: &Capture) -> FinishedTool {
    let events = sink.events();
    let last = events.last().expect("an ending");
    terminal(last).clone()
}

fn executed<'row>(result: &'row ToolExecutionResult, safe_result: &'row str) -> ExecutedRow<'row> {
    ExecutedRow {
        result,
        safe_result,
        result_memory: ToolResultMemory::inline(safe_result.len(), safe_result.len(), false),
        diff_entry: None,
    }
}

#[test]
fn subagent_completion_preview_updates_progress_without_publishing_a_terminal() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut child = call("child", "subagent");
    child.arguments_json = r#"{"action":"run","task":"inspect auth"}"#.to_owned();

    assert_eq!(
        publish_subagent_completion_preview(
            &context,
            &child,
            &ToolExecutionResult::success(r#"{"ok":true,"pending":true}"#),
        ),
        Ok(true)
    );

    assert_eq!(
        sink.events(),
        vec![ToolLifecycleEvent::Progress {
            id: ToolLifecycleId::new(ROW_TURN, call_id("child")),
            text: "\u{25cf} Subagent still running \u{b7} inspect auth".to_owned(),
        }]
    );
}

#[test]
fn a_failed_subagent_preview_reads_as_its_failure_and_other_tools_publish_nothing() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);

    assert_eq!(
        publish_subagent_completion_preview(
            &context,
            &call("r-read", "read_file"),
            &ToolExecutionResult::success("contents"),
        ),
        Ok(false)
    );
    assert_eq!(sink.count(), 0);

    assert_eq!(
        publish_subagent_completion_preview(
            &context,
            &call("child", "subagent"),
            &ToolExecutionResult::failure("boom"),
        ),
        Ok(true)
    );
    assert_eq!(
        sink.events(),
        vec![ToolLifecycleEvent::Progress {
            id: ToolLifecycleId::new(ROW_TURN, call_id("child")),
            text: "Failed subagent -".to_owned(),
        }]
    );
}

#[test]
fn a_question_is_its_own_row_so_none_is_opened_for_it() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);

    assert_eq!(
        start_tool_visible_lifecycle(&context, None, &call("r-ask", "ask_user_question"), None),
        Ok(false)
    );
    assert_eq!(sink.count(), 0);
}

#[test]
fn a_row_that_opens_carries_what_was_asked_with_the_secret_taken_out() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut asked = call("r-read", "read_file");
    asked.arguments_json = "AI_GATEWAY_API_KEY=abcdefghijklmnop".to_owned();

    assert!(
        start_tool_visible_lifecycle(&context, None, &asked, Some("notes.md")).expect("a sink that accepts everything")
    );

    let events = sink.events();
    assert_eq!(events.len(), 2);
    let ToolLifecycleEvent::AuthoritativeStarted(started) = &events[0] else {
        panic!("expected a start, got {:?}", events[0]);
    };
    assert_eq!(started.tool_name, tool("read_file"));
    assert_eq!(started.activity_kind, ToolActivityKind::Read);
    let arguments = started.arguments_json.as_deref().expect("the arguments");
    assert!(arguments.contains("[redacted]"), "{arguments}");
    assert!(!arguments.contains("abcdefghijklmnop"), "{arguments}");
    assert_eq!(progress_text(&events[1]), "doing read_file notes.md");
}

#[test]
fn a_row_stands_even_when_the_line_under_it_never_goes_out() {
    let registry = registry();
    let sink = Capture {
        fail_progress: true,
        ..Capture::default()
    };
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);

    assert!(
        start_tool_visible_lifecycle(&context, None, &call("r-read", "read_file"), None)
            .expect("a sink that only refuses progress")
    );
    assert_eq!(sink.count(), 1);
}

#[test]
fn the_word_a_row_closes_under_says_how_it_ended() {
    assert_eq!(DeniedStatusLabel::Cancelled.text(), "Cancelled");
    assert_eq!(DeniedStatusLabel::Cancelled.outcome_kind(), ToolOutcomeKind::Cancelled);
    assert_eq!(DeniedStatusLabel::Unknown.text(), "May have executed");
    assert_eq!(DeniedStatusLabel::Unknown.outcome_kind(), ToolOutcomeKind::Unknown);
    assert_eq!(DeniedStatusLabel::Failed.text(), "Failed");
    assert_eq!(DeniedStatusLabel::Failed.outcome_kind(), ToolOutcomeKind::Failed);
    let refused = DeniedStatusLabel::Denied("Not permitted".to_owned());
    assert_eq!(refused.text(), "Not permitted");
    assert_eq!(refused.outcome_kind(), ToolOutcomeKind::Denied);
}

#[test]
fn a_row_that_was_never_opened_has_nothing_to_close() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let read = call("r-read", "read_file");
    let result = ToolExecutionResult::success("done");

    finish_denied_tool_status(&context, &read, VisibleRow::Never, None, &DeniedStatusLabel::Failed)
        .expect("nothing to publish");
    finish_executed_tool_status(&context, &read, VisibleRow::Never, None, executed(&result, "done"))
        .expect("nothing to publish");
    finish_committed_file_status(
        &context,
        &read,
        VisibleRow::Never,
        None,
        PreviewSummary {
            additions: 2,
            deletions: 1,
            truncated: false,
        },
    )
    .expect("nothing to publish");

    assert_eq!(sink.count(), 0);
}

#[test]
fn a_mutation_that_changed_nothing_says_so_in_its_own_words() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let wrote = call("r-write", "write_file");
    let result = ToolExecutionResult::success("No changes to notes.md");

    finish_executed_tool_status(
        &context,
        &wrote,
        VisibleRow::Open,
        Some("notes.md"),
        executed(&result, "No changes to notes.md"),
    )
    .expect("a sink that accepts everything");

    let finished = last_terminal(&sink);
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Completed);
    assert_eq!(finished.outcome.summary, "No changes to notes.md");
}

#[test]
fn a_call_the_host_refused_after_admission_closes_as_denied() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let wrote = call("r-write", "write_file");
    let mut refused = ToolExecutionResult::failure("the host refused the change");
    refused.denied = true;

    finish_executed_tool_status(
        &context,
        &wrote,
        VisibleRow::Open,
        Some("notes.md"),
        executed(&refused, "the host refused the change"),
    )
    .expect("a sink that accepts everything");

    let finished = last_terminal(&sink);
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Denied);
    assert!(
        finished.outcome.summary.starts_with("Denied"),
        "{}",
        finished.outcome.summary
    );

    let mut failed = ToolExecutionResult::failure("disk full");
    failed.failure_kind = crate::tool_contracts::ToolFailureKind::None;
    finish_executed_tool_status(
        &context,
        &wrote,
        VisibleRow::Open,
        Some("notes.md"),
        executed(&failed, "disk full"),
    )
    .expect("a sink that accepts everything");
    assert_eq!(last_terminal(&sink).outcome.kind, ToolOutcomeKind::Failed);
}

#[test]
fn a_shell_call_that_named_fields_the_action_does_not_take_counts_them() {
    for (fields, expected) in [(1, "1 invalid field"), (2, "2 invalid fields")] {
        let registry = registry();
        let sink = Capture::default();
        let markers = DiffMarkerStyles::default();
        let context = row_context(&sink, &registry, &markers);
        let ran = call("cmd_1", "terminal");
        let safe_result = serde_json::json!({
            "error": {
                "code": trogonai_harness_contracts::failure::INVALID_ACTION_FIELDS_CODE,
                "action": "run",
                "invalid_fields": vec!["field"; fields],
            }
        })
        .to_string();
        let result = ToolExecutionResult::failure("no");

        finish_executed_tool_status(&context, &ran, VisibleRow::Open, None, executed(&result, &safe_result))
            .expect("a sink that accepts everything");

        let finished = last_terminal(&sink);
        assert_eq!(finished.outcome.kind, ToolOutcomeKind::Failed);
        assert_eq!(finished.outcome.summary, format!("Failed terminal - · {expected}"));
    }
}

#[test]
fn a_change_the_call_made_is_counted_beside_what_it_did() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let edited = call("edit_1", "edit_file");
    let result = ToolExecutionResult::success("written");
    let payload = DiffEntryPayload {
        preview: Vec::new(),
        additions: 3,
        deletions: 1,
        full: None,
    };

    finish_executed_tool_status(
        &context,
        &edited,
        VisibleRow::Open,
        Some("notes.md"),
        ExecutedRow {
            diff_entry: Some(&payload),
            ..executed(&result, "written")
        },
    )
    .expect("a sink that accepts everything");

    let summary = last_terminal(&sink).outcome.summary;
    assert!(summary.starts_with("did edit_file notes.md"), "{summary}");
    assert!(summary.contains("+3"), "{summary}");
    assert!(summary.contains("-1"), "{summary}");
}

#[test]
fn a_committed_change_is_counted_beside_what_it_wrote() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);

    finish_committed_file_status(
        &context,
        &call("r-write", "write_file"),
        VisibleRow::Open,
        Some("notes.md"),
        PreviewSummary {
            additions: 4,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("a sink that accepts everything");

    let finished = last_terminal(&sink);
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Completed);
    assert!(
        finished.outcome.summary.starts_with("did write_file notes.md"),
        "{}",
        finished.outcome.summary
    );
    assert!(finished.outcome.summary.contains("+4"));
    assert!(finished.result.is_none());
}

#[test]
fn a_step_that_failed_closes_every_row_it_had_opened() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();
    open_row(&mut statuses, &sink, "r-read", "read_file");
    open_row(&mut statuses, &sink, "s-read", "read_file");

    statuses.settle_failed_step(
        &context,
        &Tracer::disabled(),
        &[call("r-read", "read_file"), call("s-read", "read_file")],
        "ContextGateFailed",
    );

    let terminals: Vec<_> = sink
        .events()
        .into_iter()
        .filter_map(|event| match event {
            ToolLifecycleEvent::Terminal(finished) => Some(finished.outcome.kind),
            _ => None,
        })
        .collect();
    assert_eq!(terminals, vec![ToolOutcomeKind::Failed, ToolOutcomeKind::Failed]);
}

#[test]
fn a_row_that_will_not_close_does_not_take_the_other_rows_with_it() {
    let registry = registry();
    let sink = Capture {
        fail_terminal: true,
        ..Capture::default()
    };
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();
    let capture = Arc::new(CapturingTraceSink::new());
    let tracer = Tracer::disabled()
        .with_scopes(ScopeFilter::configured(Some("tool")))
        .with_sink(capture.clone());

    statuses.settle_failed_step(
        &context,
        &tracer,
        &[call("r-read", "read_file"), call("s-read", "read_file")],
        "ContextGateFailed",
    );

    let written = capture.written();
    assert!(written.contains("call_id=r-read"), "{written}");
    assert!(written.contains("call_id=s-read"), "{written}");
    assert!(written.contains("original_err=ContextGateFailed"), "{written}");
}

#[test]
fn a_call_settles_once_however_many_paths_try_to_settle_it() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();
    open_row(&mut statuses, &sink, "r-read", "read_file");
    let read = call("r-read", "read_file");

    assert_eq!(
        statuses.settle_admitted_call(&context, &read, &DeniedStatusLabel::Failed),
        Ok(true)
    );
    assert_eq!(
        statuses.settle_admitted_call(&context, &read, &DeniedStatusLabel::Failed),
        Ok(false)
    );
    assert_eq!(sink.count(), 3);
}

#[test]
fn a_settlement_that_could_not_be_published_leaves_the_call_settleable() {
    let registry = registry();
    let markers = DiffMarkerStyles::default();
    let refusing = Capture {
        fail_terminal: true,
        ..Capture::default()
    };
    let accepting = Capture::default();
    let mut statuses = ProvisionalToolStatuses::new();
    open_row(&mut statuses, &refusing, "r-read", "read_file");
    let read = call("r-read", "read_file");

    assert_eq!(
        statuses.finish_denied_call(
            &row_context(&refusing, &registry, &markers),
            &read,
            AuthoritativeStart::Withheld,
            None,
            &DeniedStatusLabel::Failed,
        ),
        Err(LifecycleDeliveryFailedError)
    );
    assert!(!statuses.has_terminal(&read.id));

    assert_eq!(
        statuses.finish_denied_call(
            &row_context(&accepting, &registry, &markers),
            &read,
            AuthoritativeStart::Withheld,
            None,
            &DeniedStatusLabel::Failed,
        ),
        Ok(true)
    );
    assert_eq!(last_terminal(&accepting).outcome.kind, ToolOutcomeKind::Failed);
}

#[test]
fn a_call_that_opens_no_row_and_never_had_one_has_nowhere_to_settle() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();
    let asked = call("r-ask", "ask_user_question");

    assert_eq!(
        statuses.settle_admitted_call(&context, &asked, &DeniedStatusLabel::Failed),
        Ok(false)
    );
    assert_eq!(sink.count(), 0);
    assert!(!statuses.has_terminal(&asked.id));
}

#[test]
fn a_call_with_no_row_gets_one_opened_so_its_ending_has_somewhere_to_go() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();

    assert_eq!(
        statuses.settle_admitted_call(&context, &call("r-read", "read_file"), &DeniedStatusLabel::Failed,),
        Ok(true)
    );

    let events = sink.events();
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], ToolLifecycleEvent::AuthoritativeStarted(_)));
    assert_eq!(terminal(&events[2]).outcome.kind, ToolOutcomeKind::Failed);
}

#[test]
fn a_call_the_provider_renamed_settles_under_the_row_it_was_announced_on() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();
    open_row(&mut statuses, &sink, "first", "read_file");
    let renamed = call("second", "read_file").announced_as(call_id("first"));

    assert_eq!(
        statuses.settle_admitted_call(&context, &renamed, &DeniedStatusLabel::Failed),
        Ok(true)
    );

    assert_eq!(last_terminal(&sink).id.call, call_id("first"));
    assert!(!statuses.has(&call_id("first")));
}

#[test]
fn a_call_the_model_heard_about_but_that_never_ran_closes_as_deferred() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();
    open_row(&mut statuses, &sink, "r-read", "read_file");

    assert_eq!(
        statuses.settle_deferred_call(&context, &call("r-read", "read_file")),
        Ok(true)
    );

    let finished = last_terminal(&sink);
    assert_eq!(finished.outcome.kind, ToolOutcomeKind::Deferred);
    assert!(
        finished.outcome.summary.starts_with(
            ToolDeferral::ContextChanged
                .status_label()
                .expect("the context deferral shows a status word")
        ),
        "{}",
        finished.outcome.summary
    );
}

#[test]
fn only_the_provider_calls_that_have_a_row_get_one_closed() {
    let registry = registry();
    let sink = Capture::default();
    let markers = DiffMarkerStyles::default();
    let context = row_context(&sink, &registry, &markers);
    let mut statuses = ProvisionalToolStatuses::new();
    open_row(&mut statuses, &sink, "r-search", "web_search");

    statuses
        .finish_rejected_completions(
            &context,
            &[call("r-search", "web_search"), call("search_2", "web_search")],
        )
        .expect("a sink that accepts everything");

    let endings = sink
        .events()
        .iter()
        .filter(|event| matches!(event, ToolLifecycleEvent::Terminal(_)))
        .count();
    assert_eq!(endings, 1);
    assert_eq!(last_terminal(&sink).id.call, call_id("r-search"));
}

#[test]
fn a_step_that_said_nothing_is_a_silent_one() {
    assert_eq!(StepSpeech::of(None, false), StepSpeech::Silent);
    assert_eq!(StepSpeech::of(Some(""), false), StepSpeech::Silent);
    assert!(!StepSpeech::Silent.spoke());
    assert!(!StepSpeech::Silent.breaks_the_line());
}

#[test]
fn a_step_that_spoke_closes_its_words_before_the_tools() {
    let speech = StepSpeech::of(Some("reading the file"), false);

    assert_eq!(speech, StepSpeech::SpokeAndBreaks);
    assert!(speech.spoke());
    assert!(speech.breaks_the_line());
}

#[test]
fn a_step_that_spoke_into_a_question_lets_the_question_close_them() {
    let speech = StepSpeech::of(Some("one moment"), true);

    assert_eq!(speech, StepSpeech::SpokeIntoAQuestion);
    assert!(speech.spoke());
    assert!(!speech.breaks_the_line());
}

#[test]
fn a_question_after_silence_is_still_silence() {
    assert_eq!(StepSpeech::of(None, true), StepSpeech::Silent);
}

#[test]
fn a_row_opened_when_the_call_was_reached_owes_nothing_later() {
    let row = CallRow::opened();
    assert_eq!(row.visible(), VisibleRow::Open);
    assert!(!row.opens_late());
}

#[test]
fn a_row_held_back_is_opened_when_the_call_is_settled_without_running() {
    for row in [CallRow::held_back(true, false), CallRow::held_back(false, true)] {
        assert_eq!(row.visible(), VisibleRow::Never);
        assert!(row.opens_late());
    }
}

#[test]
fn a_call_with_no_reason_to_hold_a_row_back_never_grows_one() {
    let row = CallRow::held_back(false, false);
    assert_eq!(row.visible(), VisibleRow::Never);
    assert!(!row.opens_late());
}

#[test]
fn a_row_that_has_been_opened_is_not_opened_again() {
    let mut row = CallRow::held_back(true, false);
    row.opens();
    assert_eq!(row.visible(), VisibleRow::Open);
    assert!(!row.opens_late());
}

fn shell_call(id: &str, arguments_json: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a static call id"),
        tool("terminal"),
        arguments_json.to_owned(),
    )
}

#[test]
fn fallback_tool_display_maps_search_aliases_and_registered_tools() {
    let registry = registry();
    for name in ["exa_search", "perplexity_search"] {
        assert_eq!(fallback_tool_display(&registry, name), "web search");
    }
    assert_eq!(fallback_tool_display(&registry, "read_file"), "tool call");
    assert_eq!(fallback_tool_display(&registry, "run_command"), "tool call");
    assert_eq!(fallback_tool_display(&registry, "mcp_custom"), "mcp_custom");
}

#[test]
fn shell_command_presentation_projects_output_delta_without_changing_other_results() {
    let shell = shell_call("shell-result", r#"{"output_delta":"visible output\n","exit_code":0}"#);
    assert_eq!(
        presented_tool_result(
            &shell,
            ToolActivityKind::Command,
            r#"{"output_delta":"visible output\n","exit_code":0}"#
        ),
        "visible output\n"
    );
    assert_eq!(
        presented_tool_result(&shell, ToolActivityKind::Command, "not-json"),
        "not-json"
    );
    let read = call("read-result", "read_file");
    assert_eq!(
        presented_tool_result(&read, ToolActivityKind::Read, "unchanged"),
        "unchanged"
    );
}

#[test]
fn command_and_terminal_outcome_decisions_name_how_the_row_closed() {
    assert_eq!(
        command_outcome_decision(CommandProcessOutcome::Exited { code: 0 }).label,
        "Ran"
    );
    assert_eq!(
        command_outcome_decision(CommandProcessOutcome::Exited { code: 7 }).label,
        "Exited 7"
    );
    assert_eq!(
        terminal_action_outcome_decision(TerminalActionPresentation::Returned(
            TerminalReturnPresentation::ConditionMet
        ))
        .label,
        "Condition met for"
    );
}
