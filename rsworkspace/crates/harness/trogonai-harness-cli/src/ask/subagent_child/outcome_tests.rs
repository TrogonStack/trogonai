//! Unit tests for the `ask::subagent_child` module that run a whole child turn.

mod constants;

use super::tests::{
    CHILD, NoHostAuthority, ROOT, TOOL_CALL_TURN, open_child, open_child_at, open_writable_root_and_store,
    with_scripted_ask_context,
};
use super::*;
use std::time::Duration;

use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;
use trogonai_harness_agent::subagent_execution::turn_context::SessionWrite;
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_subagent::{AdmissionInput, OperationId};
use trogonai_harness_types::{SessionId, UnixMillis, WorkId};

use crate::ask::test_fixtures::SharedScriptedTransport;
use constants::CHILD_SAYS_DONE;

fn with_needle_child(
    transport: ScriptedTransport,
    steps: trogonai_harness_config::MaxAgentSteps,
    check: impl FnOnce(&mut TurnContext<'_>, Result<RunOutcome, ServiceError>),
) {
    with_child(
        transport,
        steps,
        trogonai_harness_contracts::PermissionMode::Ask,
        |turn, result, _| {
            check(turn, result);
        },
    );
}

fn with_child(
    transport: ScriptedTransport,
    steps: trogonai_harness_config::MaxAgentSteps,
    permission_mode: trogonai_harness_contracts::PermissionMode,
    check: impl FnOnce(&mut TurnContext<'_>, Result<RunOutcome, ServiceError>, &MemoryFileSystem),
) {
    with_child_configured(transport, steps, permission_mode, |_ctx| {}, check);
}

/// [`with_child`], with the context `configure`d before the child runs.
fn with_child_configured(
    transport: ScriptedTransport,
    steps: trogonai_harness_config::MaxAgentSteps,
    permission_mode: trogonai_harness_contracts::PermissionMode,
    configure: impl FnOnce(&mut AskContext<'_, SharedScriptedTransport>),
    check: impl FnOnce(&mut TurnContext<'_>, Result<RunOutcome, ServiceError>, &MemoryFileSystem),
) {
    let transport = SharedScriptedTransport::new(transport);
    with_scripted_ask_context(transport, |ctx| {
        configure(ctx);
        ctx.permission_mode = permission_mode;
        ctx.agent_step_limit = steps;
        let memory = Arc::new(MemoryFileSystem::new().with_file("/w/needle.txt", "needle-phrase"));
        ctx.deps.tool_registry =
            super::super::test_fixtures::shipped_registry_over("/w/.managed-skills", "/w", &memory);
        ctx.files = Arc::clone(&memory) as Arc<dyn trogonai_harness_host::fs::FileSystem>;
        ctx.deps.host = trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::current(),
            Arc::clone(&ctx.clock) as Arc<dyn trogonai_harness_host::Clock>,
            Arc::clone(&memory) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
            Arc::new(OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
            Arc::new(trogonai_harness_host::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
            Arc::new(trogonai_harness_host::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
        )
        .with_directories(Arc::clone(&memory) as Arc<dyn trogonai_harness_host::DirectoryTree>)
        .build();
        let host = ctx.session_host();
        let store = open_writable_root_and_store(ctx, &host);
        let mut opened = open_child(&store, &host);
        let start = ChildSessionStart {
            options: trogonai_harness_session::log::Options::default(),
            wait: trogonai_harness_session::HeldCommitWait {
                within: Duration::from_secs(5),
                clock: Arc::clone(&ctx.clock),
                timer: Arc::clone(&ctx.timer),
                cancel: ctx.cancel.clone(),
            },
        };
        let runner = AskChild::new(ctx);
        let runtime = Rc::new(Runtime::new(
            &store,
            &host,
            SessionId::new(ROOT).expect("a session id"),
            &NoHostAuthority,
            &start,
        ));
        runner.bind_shared(&runtime);
        let options = trogonai_harness_session::log::Options::default();
        let write = SessionWrite {
            options: &options,
            host: &host,
        };
        let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
            .expect("a fresh child turn")
            .running_work(WorkId::new("r-work").expect("a work id"));
        let mut admission =
            AdmissionSnapshot::captured(AdmissionInput::new(ROOT, CHILD, "model")).expect("a child admission");
        admission.permission_mode = permission_mode;
        let message = QueuedMessage::new(
            OperationId::new("r-work").expect("an operation id"),
            SessionId::new(ROOT).expect("a session id"),
            "find the needle and explain the result",
            UnixMillis::new(1),
        );
        let result =
            futures_executor::block_on(runner.run(&mut turn, message, admission, &CancelToken::new(), &mut None));
        check(&mut turn, result, &memory);
        assert_eq!(Rc::strong_count(&runtime), 1, "the runner must not retain its runtime");
        drop(runtime);
        assert!(matches!(&*runner.runtime.borrow(), RuntimeBinding::Shared(runtime) if runtime.upgrade().is_none()));
    });
}

fn first_retained_needle_search(turn: &mut TurnContext<'_>) {
    let history = turn.session_runtime().history();
    let terminal = history.last().expect("a retained failed terminal");
    let execution = terminal.execution().expect("the child's execution");
    let step = execution.tool_steps.first().expect("the real tool execution");
    let tool_result = step.tool_results.first().expect("a retained tool result");
    assert_eq!(tool_result.tool_name.as_str(), "grep_files");
    assert!(tool_result.status.succeeded());
    assert!(tool_result.output.contains("needle-phrase"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_that_exhausts_its_steps_preserves_partial_work_without_claiming_completion() {
    with_needle_child(
        ScriptedTransport::new().answering(ScriptedReply::new(200).body(TOOL_CALL_TURN.as_bytes())),
        trogonai_harness_config::MaxAgentSteps::from_count(1),
        |turn, result| {
            assert!(turn.committed(), "partial work must survive exhaustion");
            first_retained_needle_search(turn);
            assert_eq!(result, Err(ServiceError::StepLimitReached));
        },
    );
}

/// Runs the needle child under a run cap of `run_steps` and a child cap of
/// `child_steps`, against a model that would keep going after its first call.
fn with_needle_child_capped(
    run_steps: trogonai_harness_config::MaxAgentSteps,
    child_steps: trogonai_harness_config::MaxAgentSteps,
    check: impl FnOnce(&mut TurnContext<'_>, Result<RunOutcome, ServiceError>),
) {
    const COMPLETION: &str = "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\ndata: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\ndata: [DONE]\n\n";
    with_child_configured(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(TOOL_CALL_TURN.as_bytes()))
            .answering(ScriptedReply::new(200).body(COMPLETION.as_bytes())),
        run_steps,
        trogonai_harness_contracts::PermissionMode::Ask,
        |ctx| ctx.subagent_step_limit = child_steps,
        |turn, result, _| check(turn, result),
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_stops_at_its_own_step_cap_while_the_run_has_none() {
    with_needle_child_capped(
        trogonai_harness_config::MaxAgentSteps::Unbounded,
        trogonai_harness_config::MaxAgentSteps::from_count(1),
        |turn, result| {
            assert!(turn.committed(), "partial work must survive exhaustion");
            first_retained_needle_search(turn);
            assert_eq!(result, Err(ServiceError::StepLimitReached));
        },
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_looser_child_step_cap_does_not_lift_the_runs_own() {
    with_needle_child_capped(
        trogonai_harness_config::MaxAgentSteps::from_count(1),
        trogonai_harness_config::MaxAgentSteps::from_count(9),
        |turn, result| {
            assert!(turn.committed(), "partial work must survive exhaustion");
            first_retained_needle_search(turn);
            assert_eq!(result, Err(ServiceError::StepLimitReached));
        },
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_stops_with_token_limit_once_its_parent_reaches_its_ceiling() {
    // A tool call that costs a thousand tokens, then the answer the child
    // would give if it were let go on.
    const COSTLY_TOOL_CALL_TURN: &str = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"grep_files\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"pattern\\\":\\\"needle-phrase\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"grep_files\",\"input\":{\"pattern\":\"needle-phrase\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"},",
        "\"usage\":{\"inputTokens\":{\"total\":900},\"outputTokens\":{\"total\":100}}}\n\n",
        "data: [DONE]\n\n",
    );
    const COMPLETION: &str = "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\ndata: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\ndata: [DONE]\n\n";
    with_child_configured(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(COSTLY_TOOL_CALL_TURN.as_bytes()))
            .answering(ScriptedReply::new(200).body(COMPLETION.as_bytes())),
        trogonai_harness_config::MaxAgentSteps::Unbounded,
        trogonai_harness_contracts::PermissionMode::Ask,
        |ctx| {
            // The run has 600 of its 1500 tokens left when it delegates.
            ctx.session_tokens = trogonai_harness_config::MaxSessionTokens::from_count(1500);
            assert!(
                ctx.tokens_spent
                    .set(trogonai_harness_agent::session_spend::SessionTokens::starting_at(900))
                    .is_ok()
            );
        },
        |turn, result, _| {
            assert!(turn.committed(), "partial work must survive the ceiling");
            first_retained_needle_search(turn);
            assert_eq!(result, Err(ServiceError::TokenLimitReached));
        },
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_with_steps_to_spare_under_both_caps_finishes_its_work() {
    with_needle_child_capped(
        trogonai_harness_config::MaxAgentSteps::from_count(9),
        trogonai_harness_config::MaxAgentSteps::from_count(4),
        |turn, result| {
            first_retained_needle_search(turn);
            assert_eq!(result, Ok(RunOutcome::Completed));
        },
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_whose_tool_steps_stop_producing_evidence_reports_the_stall() {
    let rounds = 2 * trogonai_harness_agent::runtime_config::ToolProgressPolicy::DEFAULT
        .stall_limit()
        .get();
    let transport = (0..rounds).fold(ScriptedTransport::new(), |transport, round| {
        let turn = TOOL_CALL_TURN.replace("\"c1\"", &format!("\"c{round}\""));
        transport.answering(ScriptedReply::new(200).body(turn.as_bytes()))
    });
    with_needle_child(
        transport,
        trogonai_harness_config::MaxAgentSteps::Unbounded,
        |turn, result| {
            assert!(turn.committed(), "the repeated searches must survive the stall");
            first_retained_needle_search(turn);
            assert_eq!(result, Err(ServiceError::ToolProgressStalled));
        },
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_commits_write_and_edit_through_the_canonical_mutation_path() {
    fn tool_turn(id: &str, name: &str, input: serde_json::Value) -> String {
        [
            serde_json::json!({"type":"tool-input-start","id":id,"toolName":name}),
            serde_json::json!({"type":"tool-input-delta","id":id,"delta":input.to_string()}),
            serde_json::json!({"type":"tool-input-end","id":id}),
            serde_json::json!({"type":"tool-call","toolCallId":id,"toolName":name,"input":input}),
            serde_json::json!({"type":"finish","finishReason":{"unified":"tool-calls"}}),
        ]
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect::<String>()
            + "data: [DONE]\n\n"
    }
    let write = tool_turn(
        "write-1",
        "write_file",
        serde_json::json!({"path":"mutation.txt","content":"before\n"}),
    );
    let edit = tool_turn(
        "edit-1",
        "edit_file",
        serde_json::json!({"path":"mutation.txt","old_string":"before","new_string":"after"}),
    );
    let completion = "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\ndata: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\ndata: [DONE]\n\n";
    let transport = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(write.as_bytes()))
        .answering(ScriptedReply::new(200).body(edit.as_bytes()))
        .answering(ScriptedReply::new(200).body(completion.as_bytes()));
    with_child(
        transport,
        trogonai_harness_config::MaxAgentSteps::Unbounded,
        trogonai_harness_contracts::PermissionMode::Yolo,
        |turn, result, files| {
            assert_eq!(result, Ok(RunOutcome::Completed));
            let history = turn.session_runtime().history();
            let execution = history
                .last()
                .expect("retained child turn")
                .execution()
                .expect("child execution");
            let results = execution
                .tool_steps
                .iter()
                .flat_map(|step| &step.tool_results)
                .collect::<Vec<_>>();
            assert_eq!(results.len(), 2);
            assert_eq!(results[0].tool_name.as_str(), "write_file");
            assert_eq!(results[1].tool_name.as_str(), "edit_file");
            for result in results {
                assert!(result.status.succeeded(), "child mutation failed: {}", result.output);
            }
            assert_eq!(files.snapshot("/w/mutation.txt").as_deref(), Some("after\n"));
        },
    );
}

/// One model step that calls `name`, then the stream's end.
fn one_tool_call(id: &str, name: &str, input: serde_json::Value) -> String {
    [
        serde_json::json!({"type":"tool-input-start","id":id,"toolName":name}),
        serde_json::json!({"type":"tool-input-delta","id":id,"delta":input.to_string()}),
        serde_json::json!({"type":"tool-input-end","id":id}),
        serde_json::json!({"type":"tool-call","toolCallId":id,"toolName":name,"input":input}),
        serde_json::json!({"type":"finish","finishReason":{"unified":"tool-calls"}}),
    ]
    .iter()
    .map(|frame| format!("data: {frame}\n\n"))
    .collect::<String>()
        + "data: [DONE]\n\n"
}

/// Runs a child that tries one `write_file` under `permission_mode`, and
/// answers what the run's stderr held afterwards.
fn stderr_after_a_child_tries_to_write(
    permission_mode: trogonai_harness_contracts::PermissionMode,
    check: impl FnOnce(&mut TurnContext<'_>, Result<RunOutcome, ServiceError>, &MemoryFileSystem),
) -> String {
    let write = one_tool_call(
        "write-1",
        "write_file",
        serde_json::json!({"path":"blocked.txt","content":"written\n"}),
    );
    let transport = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(write.as_bytes()))
        .answering(ScriptedReply::new(200).body(CHILD_SAYS_DONE.as_bytes()));
    let stderr = Arc::new(std::sync::Mutex::new(String::new()));
    let captured = Arc::clone(&stderr);
    with_child_configured(
        transport,
        trogonai_harness_config::MaxAgentSteps::Unbounded,
        permission_mode,
        move |ctx| {
            ctx.deps.write_stderr = Arc::new(move |text| {
                captured
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push_str(text);
                Ok(())
            });
        },
        check,
    );
    stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_childs_action_that_needs_approval_is_reported_to_the_person_running_ask() {
    let stderr = stderr_after_a_child_tries_to_write(
        trogonai_harness_contracts::PermissionMode::Ask,
        |turn, result, files| {
            assert_eq!(result, Ok(RunOutcome::Completed));
            let history = turn.session_runtime().history();
            let execution = history
                .last()
                .expect("retained child turn")
                .execution()
                .expect("child execution");
            let refused = execution
                .tool_steps
                .iter()
                .flat_map(|step| &step.tool_results)
                .next()
                .expect("the refused call's result");
            assert_eq!(refused.tool_name.as_str(), "write_file");
            assert!(
                !refused.status.succeeded(),
                "the call still does not run: {}",
                refused.output
            );
            assert!(
                refused.output.contains("permission_required"),
                "the child is told why: {}",
                refused.output
            );
            assert_eq!(files.snapshot("/w/blocked.txt"), None);
        },
    );

    assert!(
        stderr.contains("a subagent's action needs approval"),
        "the person is told a subagent was blocked: {stderr}"
    );
    assert!(
        stderr.contains("blocked action: ") && stderr.contains("blocked.txt"),
        "the blocked action is named: {stderr}"
    );
    assert!(
        stderr.contains("reason=noninteractive_permission_prompt_unavailable"),
        "{stderr}"
    );
    assert!(
        stderr.contains("add a narrow matching permission rule"),
        "the person is told what would let it through: {stderr}"
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_childs_action_that_needs_no_approval_reports_nothing() {
    let stderr = stderr_after_a_child_tries_to_write(
        trogonai_harness_contracts::PermissionMode::Yolo,
        |_turn, result, files| {
            assert_eq!(result, Ok(RunOutcome::Completed));
            assert_eq!(files.snapshot("/w/blocked.txt").as_deref(), Some("written\n"));
        },
    );

    assert!(!stderr.contains("needs approval"), "nothing was blocked: {stderr}");
}

/// Rebinds the shipped file-tool components to another root over one memory
/// tree, the way the native launch rebinds them over the machine's.
struct MemoryWorkspaceTools(Arc<MemoryFileSystem>);

impl trogonai_harness_agent::workspace_tools::WorkspaceTools for MemoryWorkspaceTools {
    fn rooted_at(
        &self,
        registry: &trogonai_harness_tooling::Registry,
        root: &std::path::Path,
    ) -> Result<
        trogonai_harness_tooling::Registry,
        trogonai_harness_agent::workspace_tools::WorkspaceToolsUnavailableError,
    > {
        let mut rebound = trogonai_harness_tooling::Registry::new();
        assert!(
            trogonai_harness_tool_roles::test_components::register_file_tools(
                &mut rebound,
                &trogonai_harness_tool_roles::test_components::FILE_TOOLS,
                root,
                Arc::clone(&self.0) as Arc<dyn trogonai_harness_host::DirectoryTree>,
                Arc::clone(&self.0) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
            ),
            "the file tools are components; run mise run harness:components"
        );
        Ok(trogonai_harness_agent::workspace_tools::replacing(registry, &rebound))
    }
}

/// Runs one child whose session is rooted at `/wt`, a worktree of the run's
/// `/w`, through the real registry and the real file-tool components.
fn with_isolated_child(
    transport: ScriptedTransport,
    permission_mode: trogonai_harness_contracts::PermissionMode,
    workspace_tools: bool,
    check: impl FnOnce(&mut TurnContext<'_>, Result<RunOutcome, ServiceError>, &MemoryFileSystem),
) {
    let transport = SharedScriptedTransport::new(transport);
    with_scripted_ask_context(transport, |ctx| {
        ctx.permission_mode = permission_mode;
        ctx.agent_step_limit = trogonai_harness_config::MaxAgentSteps::Unbounded;
        let memory = Arc::new(
            MemoryFileSystem::new()
                .with_file("/w/notes.txt", "status: stable\nparent uncommitted edit\n")
                .with_file("/wt/notes.txt", "status: stable\n"),
        );
        ctx.deps.tool_registry =
            super::super::test_fixtures::shipped_registry_over("/w/.managed-skills", "/w", &memory);
        if workspace_tools {
            ctx.deps.workspace_tools = Some(Arc::new(MemoryWorkspaceTools(Arc::clone(&memory))));
        }
        ctx.files = Arc::clone(&memory) as Arc<dyn trogonai_harness_host::fs::FileSystem>;
        ctx.deps.host = trogonai_harness_host::Host::builder(
            trogonai_harness_host::Capabilities::current(),
            Arc::clone(&ctx.clock) as Arc<dyn trogonai_harness_host::Clock>,
            Arc::clone(&memory) as Arc<dyn trogonai_harness_host::fs::FileSystem>,
            Arc::new(OfflineTransport) as Arc<dyn trogonai_harness_host::HttpTransport>,
            Arc::new(trogonai_harness_host::NoSecretStore) as Arc<dyn trogonai_harness_host::secrets::SecretStore>,
            Arc::new(trogonai_harness_host::NoUrlOpener) as Arc<dyn trogonai_harness_host::secrets::UrlOpener>,
        )
        .with_directories(Arc::clone(&memory) as Arc<dyn trogonai_harness_host::DirectoryTree>)
        .build();
        let host = ctx.session_host();
        let store = open_writable_root_and_store(ctx, &host);
        let mut opened = open_child_at(&store, &host, "/wt");
        let start = ChildSessionStart {
            options: trogonai_harness_session::log::Options::default(),
            wait: trogonai_harness_session::HeldCommitWait {
                within: Duration::from_secs(5),
                clock: Arc::clone(&ctx.clock),
                timer: Arc::clone(&ctx.timer),
                cancel: ctx.cancel.clone(),
            },
        };
        let runner = AskChild::new(ctx);
        let runtime = Rc::new(Runtime::new(
            &store,
            &host,
            SessionId::new(ROOT).expect("a session id"),
            &NoHostAuthority,
            &start,
        ));
        runner.bind_shared(&runtime);
        let options = trogonai_harness_session::log::Options::default();
        let write = SessionWrite {
            options: &options,
            host: &host,
        };
        let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
            .expect("a fresh child turn")
            .running_work(WorkId::new("r-work").expect("a work id"));
        let mut admission =
            AdmissionSnapshot::captured(AdmissionInput::new(ROOT, CHILD, "model")).expect("a child admission");
        admission.permission_mode = permission_mode;
        let message = QueuedMessage::new(
            OperationId::new("r-work").expect("an operation id"),
            SessionId::new(ROOT).expect("a session id"),
            "mark the notes done",
            UnixMillis::new(1),
        );
        let result =
            futures_executor::block_on(runner.run(&mut turn, message, admission, &CancelToken::new(), &mut None));
        check(&mut turn, result, &memory);
    });
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_isolated_child_s_file_tools_read_and_edit_its_worktree_not_its_parent_s_checkout() {
    let read = one_tool_call("read-1", "read_file", serde_json::json!({"path":"notes.txt"}));
    let edit = one_tool_call(
        "edit-1",
        "edit_file",
        serde_json::json!({
            "path":"notes.txt","old_string":"status: stable","new_string":"status: done"
        }),
    );
    let transport = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(read.as_bytes()))
        .answering(ScriptedReply::new(200).body(edit.as_bytes()))
        .answering(ScriptedReply::new(200).body(CHILD_SAYS_DONE.as_bytes()));
    let yolo = trogonai_harness_contracts::PermissionMode::Yolo;
    with_isolated_child(transport, yolo, true, |turn, result, files| {
        assert_eq!(result, Ok(RunOutcome::Completed));
        let history = turn.session_runtime().history();
        let execution = history
            .last()
            .expect("retained child turn")
            .execution()
            .expect("child execution");
        let results = execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 2);
        assert!(results[0].status.succeeded(), "{}", results[0].output);
        assert!(
            !results[0].output.contains("parent uncommitted edit"),
            "the read reached the parent's checkout: {}",
            results[0].output
        );
        assert!(results[1].status.succeeded(), "{}", results[1].output);
        assert_eq!(files.snapshot("/wt/notes.txt").as_deref(), Some("status: done\n"));
        assert_eq!(
            files.snapshot("/w/notes.txt").as_deref(),
            Some("status: stable\nparent uncommitted edit\n"),
            "the parent's checkout is untouched"
        );
    });
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_absolute_path_into_the_parent_s_checkout_is_outside_an_isolated_child_s_workspace() {
    let inside = one_tool_call(
        "write-1",
        "write_file",
        serde_json::json!({"path":"inside.txt","content":"child\n"}),
    );
    let outside = one_tool_call(
        "write-2",
        "write_file",
        serde_json::json!({"path":"/w/escape.txt","content":"child\n"}),
    );
    let transport = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(inside.as_bytes()))
        .answering(ScriptedReply::new(200).body(outside.as_bytes()))
        .answering(ScriptedReply::new(200).body(CHILD_SAYS_DONE.as_bytes()));
    // Even with nothing to confirm, the file tools are admitted to the
    // child's worktree alone, so the parent's checkout is out of their reach.
    let yolo = trogonai_harness_contracts::PermissionMode::Yolo;
    with_isolated_child(transport, yolo, true, |turn, result, files| {
        assert_eq!(result, Ok(RunOutcome::Completed));
        let history = turn.session_runtime().history();
        let execution = history
            .last()
            .expect("retained child turn")
            .execution()
            .expect("child execution");
        let results = execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .collect::<Vec<_>>();
        assert_eq!(results.len(), 2);
        assert!(results[0].status.succeeded(), "{}", results[0].output);
        assert_eq!(files.snapshot("/wt/inside.txt").as_deref(), Some("child\n"));
        assert!(files.snapshot("/w/inside.txt").is_none());
        assert!(
            !results[1].status.succeeded(),
            "a write into the parent's checkout ran as the child's own: {}",
            results[1].output
        );
        assert!(files.snapshot("/w/escape.txt").is_none());
    });
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_isolated_child_whose_file_tools_cannot_be_rebound_runs_no_turn() {
    let read = one_tool_call("read-1", "read_file", serde_json::json!({"path":"notes.txt"}));
    let transport = ScriptedTransport::new()
        .answering(ScriptedReply::new(200).body(read.as_bytes()))
        .answering(ScriptedReply::new(200).body(CHILD_SAYS_DONE.as_bytes()));
    let yolo = trogonai_harness_contracts::PermissionMode::Yolo;
    with_isolated_child(transport, yolo, false, |_turn, result, files| {
        assert_eq!(result, Err(ServiceError::ProviderFailed));
        assert_eq!(files.snapshot("/wt/notes.txt").as_deref(), Some("status: stable\n"));
    });
}
