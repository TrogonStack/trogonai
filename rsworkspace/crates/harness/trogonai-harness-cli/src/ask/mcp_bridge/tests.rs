//! Unit tests for the `ask::mcp_bridge` module.

use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use trogonai_harness_host::LaunchOutcome;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, OfflineTransport, RecordingUrlOpener,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, Entropy, PrivateDirHandle, SecretStore, Timer};
use trogonai_harness_mcp::contract::ServerConfig;
use trogonai_harness_mcp::runtime::FeatureAction;
use trogonai_harness_mcp::server_runtime::catalog::{McpTool, ServerState};
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_mcp::server_runtime::tool_rendering::ContextBound;

use super::super::run::{self, RunDeps};
use super::super::test_fixtures::{TestAskConfigDeps, test_prompt_run_deps_with_process};
use super::*;
use crate::ask::run::{LoadStartupStateFn, ProcessQueuedPromptFn};
use crate::ask::test_fixtures::{ScriptedAskConfigDeps, SharedScriptedTransport};
use trogonai_harness_agent::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};
use trogonai_harness_agent::runtime_config::{GatewayTarget, RuntimeConfig};
use trogonai_harness_agent::step_run::{CallChange, CallPermission};
use trogonai_harness_contracts::PermissionAction;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_permissions::PermissionRule;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::{ModelId, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::{AccessScope, WorkspaceRoot};

async fn unreachable_process_queued_prompt() -> Result<(), run::ProcessQueuedPromptError> {
    unreachable!("these tests never open a prompt turn")
}

/// Seams over in-memory everything, so a forward can reach the activation
/// step without a home directory or a network.
fn test_mcp_seams() -> Rc<AskMcpSeams> {
    let home: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::new();
    let http: Arc<dyn trogonai_harness_host::HttpTransport> = Arc::new(OfflineTransport);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let clock = FixedClock::new();
    let timer: Arc<dyn Timer> = Arc::new(FixedTimer::on(clock.clone()));
    let clock: Arc<dyn Clock> = Arc::new(clock);
    let entropy: Arc<dyn Entropy> = Arc::new(FixedEntropy::zeroed());
    Rc::new(AskMcpSeams::new(
        home,
        http,
        secrets,
        clock,
        timer,
        entropy,
        "0.0.0-test",
    ))
}

// Reloads only run in the interactive application.
#[test]
fn unchanged_reload_diagnostics_survive_a_borrower_refresh_and_return() {
    let seams = test_mcp_seams();
    let runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    let generation = runtime.generation().get();
    let owner = Arc::new(Mutex::new(Some(runtime)));
    let cancel = CancelToken::new();
    let mut lease = AskMcpLease::take(&owner, &seams, &cancel).expect("active borrower");
    let mut candidate = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    candidate
        .workspace_diagnostics
        .push(trogonai_harness_mcp::project_config::WorkspaceDiagnostic {
            server_name: Some("invalid-workspace-server".to_owned()),
            environment_variable: None,
            environment_field: None,
            cause: trogonai_harness_mcp::project_config::WorkspaceDiagnosticCause::InvalidEntry,
        });
    assert_eq!(seams.retain_unchanged_runtime(&owner, &candidate), Some(generation));
    lease.pair();
    drop(lease);
    let resident = owner.lock().unwrap();
    assert_eq!(
        resident.as_ref().unwrap().workspace_diagnostics,
        candidate.workspace_diagnostics
    );
    assert_eq!(resident.as_ref().unwrap().generation().get(), generation);
}

#[test]
fn a_new_active_lease_retires_old_facts_and_survives_stale_refresh_and_return() {
    let seams = test_mcp_seams();
    let first = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    let first_generation = first.generation().get();
    let first_retiring = first.retiring();
    let owner = Arc::new(Mutex::new(Some(first)));
    let cancel = CancelToken::new();
    let mut old = AskMcpLease::take(&owner, &seams, &cancel).expect("old lease");
    assert_eq!(
        seams.leased_catalog(&owner).unwrap().runtime_generation(),
        first_generation
    );
    let replacement = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    let replacement_generation = replacement.generation().get();
    *owner.lock().unwrap() = Some(replacement);
    assert!(
        seams.leased_catalog(&owner).is_none(),
        "a present replacement invalidates old facts"
    );
    let current = AskMcpLease::take(&owner, &seams, &cancel).expect("new lease");
    assert!(first_retiring.load(Ordering::Acquire));
    old.pair();
    assert_eq!(
        seams.leased_catalog(&owner).unwrap().runtime_generation(),
        replacement_generation
    );
    drop(old);
    assert!(
        owner.lock().unwrap().is_none(),
        "old return must not steal the current lease cell"
    );
    assert_eq!(
        seams.leased_catalog(&owner).unwrap().runtime_generation(),
        replacement_generation
    );
    cancel.cancel();
    assert!(
        seams.leased_catalog(&owner).is_none(),
        "cancelled facts are unavailable"
    );
    drop(current);
    assert_eq!(
        owner.lock().unwrap().as_ref().unwrap().generation().get(),
        replacement_generation
    );
    assert!(seams.leased_catalog(&owner).is_none(), "returned facts are unavailable");
}

#[test]
fn disabling_a_leased_runtime_retires_its_facts_and_prevents_its_return() {
    let seams = test_mcp_seams();
    let runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    let retiring = runtime.retiring();
    let owner = Arc::new(Mutex::new(Some(runtime)));
    let cancel = CancelToken::new();
    let lease = AskMcpLease::take(&owner, &seams, &cancel).unwrap();
    assert!(seams.leased_catalog(&owner).is_some());
    assert!(seams.replace_runtime(&owner, None).is_none());
    assert!(retiring.load(Ordering::Acquire));
    assert!(seams.leased_catalog(&owner).is_none());
    drop(lease);
    assert!(owner.lock().unwrap().is_none(), "disabled owner must stay absent");
}

/// An [`AskContext`] over [`test_prompt_run_deps_with_process`], with
/// `prepare` given the chance to say what MCP the run has before the
/// context is built. Mirrors `ask/tool_permission.rs`'s own
/// `with_ask_context`, which none of these tests can reuse because it is
/// private to that module's tests and settles `deps` itself.
fn with_ask_context<Prepare, Body, Out>(prepare: Prepare, body: Body) -> Out
where
    Prepare: FnOnce(&mut RunDeps<OfflineTransport>),
    Body: FnOnce(&mut AskContext<'_, OfflineTransport>) -> Out,
{
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: run::ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    prepare(&mut deps);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    body(&mut ctx)
}

#[test]
fn shutting_down_the_owner_retires_a_leased_runtime_and_prevents_its_return() {
    with_ask_context(
        |deps| deps.mcp_seams = Some(test_mcp_seams()),
        |ctx| {
            let runtime = McpRuntime::new(ElicitationCapabilities::default());
            let retiring = runtime.retiring();
            let owner = ctx.mcp.clone();
            let seams = ctx.deps.mcp_seams.clone().unwrap();
            *owner.lock().unwrap() = Some(runtime);
            let cancel = ctx.cancel.clone();
            let lease = AskMcpLease::take(&owner, &seams, &cancel).unwrap();
            assert!(seams.leased_catalog(&owner).is_some());

            futures_executor::block_on(ctx.shutdown());

            assert!(retiring.load(Ordering::Acquire));
            assert!(seams.leased_catalog(&owner).is_none());
            drop(lease);
            assert!(owner.lock().unwrap().is_none());
        },
    );
}

/// A run whose seams are there and whose runtime cell is not.
fn with_seams_and_no_runtime<Body, Out>(body: Body) -> Out
where
    Body: FnOnce(&AskContext<'_, OfflineTransport>) -> Out,
{
    with_ask_context(|deps| deps.mcp_seams = Some(test_mcp_seams()), |ctx| body(ctx))
}

/// A run whose seams are there and whose runtime is a fresh one holding
/// `servers`, so activation has something to do and nothing to connect.
fn with_runtime<Body, Out>(servers: Vec<McpServer>, retiring: bool, body: Body) -> Out
where
    Body: FnOnce(&AskContext<'_, OfflineTransport>) -> Out,
{
    with_seams_and_no_runtime(|ctx| {
        let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
        runtime.servers = servers;
        if retiring {
            runtime.retiring().store(true, Ordering::Release);
        }
        *ctx.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);
        body(ctx)
    })
}

fn search_bounds() -> SearchBounds<'static> {
    SearchBounds {
        description: ContextBound {
            effective_bytes: 256,
            source: "test",
        },
        result: ContextBound {
            effective_bytes: 4096,
            source: "test",
        },
    }
}

fn schema_bounds() -> SchemaBounds<'static> {
    SchemaBounds {
        instructions: ContextBound {
            effective_bytes: 256,
            source: "test",
        },
        schema: ContextBound {
            effective_bytes: 4096,
            source: "test",
        },
    }
}

#[test]
fn a_run_with_no_runtime_has_no_definition_to_snapshot() {
    let outcome = with_seams_and_no_runtime(|ctx| {
        futures_executor::block_on(mcp_snapshot_tool(
            ctx,
            "mcp__docs__search",
            McpToolBinding {
                runtime_generation: 0,
                connection_generation: 0,
                catalog_generation: 0,
                auth_generation: 0,
                authority_id: 0,
                definition_digest: trogonai_harness_types::ContentHash::of(b"test"),
            },
            schema_bounds(),
            Access::Unrestricted,
        ))
    });

    assert!(matches!(outcome, Ok(DefinitionSnapshot::Unavailable)));
}

#[test]
fn a_run_with_no_runtime_has_no_tool_to_validate() {
    let outcome = with_seams_and_no_runtime(|ctx| {
        futures_executor::block_on(mcp_validate_tool(ctx, "mcp__docs__search", "{}", Access::Unrestricted))
    });

    assert!(matches!(outcome, Ok(ValidationResult::NotAvailable)));
}

#[test]
fn a_run_with_no_seams_answers_the_way_a_run_with_no_runtime_does() {
    let outcome = with_ask_context(
        |_deps| (),
        |ctx| futures_executor::block_on(mcp_validate_tool(ctx, "mcp__docs__search", "{}", Access::Unrestricted)),
    );

    assert!(matches!(outcome, Ok(ValidationResult::NotAvailable)));
}

#[test]
fn a_run_with_no_runtime_has_nothing_to_call() {
    let outcome = with_seams_and_no_runtime(|ctx| {
        let seams = HeadlessMcpCallSeams::from_ctx(ctx);
        futures_executor::block_on(mcp_call_tool(
            &seams,
            "mcp__docs__search",
            None,
            "{}",
            OutputLimit::DEFAULT,
            CallOptions {
                requests: None,
                cancel_flag: None,
                progress: None,
                input_responder: None,
                continuation: None,
                access: Access::Unrestricted,
                meta: trogonai_harness_mcp::runtime::CallMeta::default(),
            },
        ))
    });

    assert!(matches!(outcome, Ok(None)));
}

#[test]
fn a_run_with_no_runtime_cannot_be_searched() {
    let outcome = with_seams_and_no_runtime(|ctx| {
        futures_executor::block_on(mcp_search_tools(
            ctx,
            SearchRequest { text: "docs", limit: 5 },
            search_bounds(),
            Access::Unrestricted,
        ))
    });

    assert!(matches!(outcome, Err(AskMcpError::NoRuntime)));
}

#[test]
fn a_run_with_no_runtime_has_no_schema_to_show() {
    let outcome = with_seams_and_no_runtime(|ctx| {
        futures_executor::block_on(mcp_tool_schema_json(
            ctx,
            "mcp__docs__search",
            schema_bounds(),
            Access::Unrestricted,
        ))
    });

    assert!(matches!(outcome, Err(AskMcpError::NoRuntime)));
}

#[test]
fn a_retiring_runtime_takes_no_more_work() {
    let outcome = with_runtime(Vec::new(), true, |ctx| {
        futures_executor::block_on(mcp_search_tools(
            ctx,
            SearchRequest { text: "docs", limit: 5 },
            search_bounds(),
            Access::Unrestricted,
        ))
    });

    assert!(matches!(outcome, Err(AskMcpError::Retired)));
}

#[test]
fn an_activated_runtime_gives_its_servers_back_to_the_cell() {
    let servers = vec![server_with_tools("docs", &["search"])];
    with_runtime(servers, false, |ctx| {
        let outcome = futures_executor::block_on(mcp_tool_schema_json(
            ctx,
            "mcp__docs__search",
            schema_bounds(),
            Access::Unrestricted,
        ));

        assert!(outcome.is_ok(), "an activated runtime answers the query");
        assert_eq!(
            ctx.mcp
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .map(|runtime| runtime.servers.len()),
            Some(1),
            "the lease has to put the servers back or the next call has none"
        );
    });
}

#[test]
fn a_feature_call_a_disabled_access_cannot_reach_names_no_server() {
    let outcome = with_runtime(vec![server_with_tools("docs", &["search"])], false, |ctx| {
        futures_executor::block_on(mcp_call_feature(
            ctx,
            FeatureRequest::new(FeatureAction::ResourceList, "docs"),
            FeatureCallOptions {
                access: Access::Disabled,
                ..FeatureCallOptions::new(1024)
            },
        ))
    });

    assert!(matches!(outcome, Err(AskMcpError::UnknownServer)));
}

#[test]
fn a_feature_call_for_a_server_the_runtime_does_not_hold_names_no_server() {
    let outcome = with_runtime(Vec::new(), false, |ctx| {
        futures_executor::block_on(mcp_call_feature(
            ctx,
            FeatureRequest::new(FeatureAction::ResourceList, "absent"),
            FeatureCallOptions::new(1024),
        ))
    });

    assert!(matches!(outcome, Err(AskMcpError::UnknownServer)));
}

fn server_with_tools(name: &str, tools: &[&str]) -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: name.to_owned(),
        ..ServerConfig::default()
    });
    server.state = ServerState::Ready;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.tools = tools
        .iter()
        .map(|tool| McpTool {
            server_name: name.to_owned(),
            original_name: (*tool).to_owned(),
            prefixed_name: format!("mcp__{name}__{tool}"),
            title: None,
            description: String::new(),
            input_schema_json: "{}".to_owned(),
            output_schema_json: None,
            icons_json: None,
            annotations_json: None,
            metadata_json: None,
            tags: Vec::new(),
            search_text: String::new(),
            server_instructions: None,
        })
        .collect();
    server
}

#[allow(clippy::arc_with_non_send_sync)]
fn mcp_with(servers: Vec<McpServer>) -> Arc<Mutex<Option<McpRuntime>>> {
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = servers;
    Arc::new(Mutex::new(Some(runtime)))
}

#[test]
fn a_second_call_to_a_borrowed_server_waits_for_it_instead_of_finding_no_tool() {
    let seams = test_mcp_seams();
    let mcp = mcp_with(vec![server_with_tools("docs", &["search"])]);
    let cancel = CancelToken::new();
    let first = futures_executor::block_on(AskMcpLease::take_tool(
        &mcp,
        &seams,
        &cancel,
        "mcp__docs__search",
        LeaseWait {
            timer: seams.timer.as_ref(),
            call_cancel: None,
        },
    ))
    .expect("nothing cancels the first call")
    .expect("the first call borrows the server");

    let mut second = Box::pin(AskMcpLease::take_tool(
        &mcp,
        &seams,
        &cancel,
        "mcp__docs__search",
        LeaseWait {
            timer: seams.timer.as_ref(),
            call_cancel: None,
        },
    ));
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    for _ in 0..3 {
        assert!(
            second.as_mut().poll(&mut context).is_pending(),
            "the second call waits while the first holds the server"
        );
    }
    drop(first);
    let second = futures_executor::block_on(second)
        .expect("nothing cancels the second call")
        .expect("the second call borrows the server once it is back");

    assert!(matches!(second.scope, McpLeaseScope::Server));
}

#[test]
fn a_call_waiting_for_a_borrowed_server_gives_up_when_that_call_is_cancelled() {
    let seams = test_mcp_seams();
    let mcp = mcp_with(vec![server_with_tools("docs", &["search"])]);
    let turn = CancelToken::new();
    let waiting = LeaseWait {
        timer: seams.timer.as_ref(),
        call_cancel: None,
    };
    let _first = futures_executor::block_on(AskMcpLease::take_tool(
        &mcp,
        &seams,
        &turn,
        "mcp__docs__search",
        waiting,
    ))
    .expect("nothing cancels the first call")
    .expect("the first call borrows the server");
    let call_cancel = AtomicBool::new(true);

    let second = futures_executor::block_on(AskMcpLease::take_tool(
        &mcp,
        &seams,
        &turn,
        "mcp__docs__search",
        LeaseWait {
            call_cancel: Some(&call_cancel),
            ..waiting
        },
    ));

    assert!(matches!(second, Err(ToolRunError::Cancelled)));
}

#[test]
fn a_call_waiting_for_a_borrowed_server_gives_up_when_the_turn_is_cancelled() {
    let seams = test_mcp_seams();
    let mcp = mcp_with(vec![server_with_tools("docs", &["search"])]);
    let cancel = CancelToken::new();
    let _first = futures_executor::block_on(AskMcpLease::take_tool(
        &mcp,
        &seams,
        &cancel,
        "mcp__docs__search",
        LeaseWait {
            timer: seams.timer.as_ref(),
            call_cancel: None,
        },
    ))
    .expect("nothing cancels the first call")
    .expect("the first call borrows the server");
    cancel.cancel();

    let second = futures_executor::block_on(AskMcpLease::take_tool(
        &mcp,
        &seams,
        &cancel,
        "mcp__docs__search",
        LeaseWait {
            timer: seams.timer.as_ref(),
            call_cancel: None,
        },
    ));

    assert!(matches!(second, Err(ToolRunError::Cancelled)));
}

#[test]
fn a_name_a_ready_server_publishes_is_a_tool_the_session_has() {
    let mcp = mcp_with(vec![server_with_tools("docs", &["search"])]);

    let has_tool = futures_executor::block_on(mcp_has_tool_in(&mcp, "mcp__docs__search", Access::Unrestricted));

    assert!(has_tool);
}

#[test]
fn a_disabled_access_grant_has_no_tools() {
    let mcp = mcp_with(vec![server_with_tools("docs", &["search"])]);

    let has_tool = futures_executor::block_on(mcp_has_tool_in(&mcp, "mcp__docs__search", Access::Disabled));

    assert!(!has_tool);
}

#[test]
fn a_session_with_no_runtime_yet_has_no_tools() {
    #[allow(clippy::arc_with_non_send_sync)]
    let mcp: Arc<Mutex<Option<McpRuntime>>> = Arc::new(Mutex::new(None));

    let has_tool = futures_executor::block_on(mcp_has_tool_in(&mcp, "mcp__docs__search", Access::Unrestricted));

    assert!(!has_tool);
}

#[test]
fn an_unknown_name_is_not_a_tool_the_session_has() {
    let mcp = mcp_with(vec![server_with_tools("docs", &["search"])]);

    let has_tool = futures_executor::block_on(mcp_has_tool_in(&mcp, "mcp__docs__missing", Access::Unrestricted));

    assert!(!has_tool);
}

#[test]
fn terminal_mode_does_not_write_the_chunk() {
    let written: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&written);
    let write_stderr: WriteFn = Arc::new(move |text| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(text.to_owned());
        Ok(())
    });

    let result = on_command_output_chunk_in(OutputMode::Terminal, &write_stderr, "chunk");

    assert!(result.is_ok());
    assert!(
        written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
}

#[test]
fn non_terminal_mode_writes_the_chunk_to_stderr() {
    let written: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&written);
    let write_stderr: WriteFn = Arc::new(move |text| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(text.to_owned());
        Ok(())
    });

    let result = on_command_output_chunk_in(OutputMode::Raw, &write_stderr, "chunk");

    assert!(result.is_ok());
    assert_eq!(
        written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_slice(),
        ["chunk".to_owned()]
    );
}

#[test]
fn a_failed_write_propagates_to_the_caller() {
    let write_stderr: WriteFn = Arc::new(|_| Err(io::Error::other("stderr closed")));

    let result = on_command_output_chunk_in(OutputMode::Raw, &write_stderr, "chunk");

    assert!(result.is_err());
}

/// One string field, so a form round trip has exactly one question to put
/// and exactly one answer to carry back.
fn one_field_form_required() -> InputRequired {
    InputRequired {
            input_requests_json: r#"{"ask":{"method":"elicitation/create","params":{"message":"Profile","requestedSchema":{"type":"object","properties":{"name":{"type":"string","title":"Name"}},"required":["name"]}}}}"#.to_owned(),
            ..InputRequired::default()
        }
}

fn form_origin(deadline_ms: i64) -> InputOrigin<'static> {
    InputOrigin {
        wire: trogonai_harness_mcp::elicitation::Wire::ModernMcp,
        server_name: "docs",
        operation: trogonai_harness_mcp::elicitation::Operation::ToolsCall("search"),
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 1,
        deadline_ms,
        lifecycle_cancel_flag: None,
    }
}

#[test]
fn dropping_an_old_native_question_wait_preserves_the_new_question() {
    let worker = Mutex::new(WorkerRuntime::default());
    let tracer = Tracer::disabled();
    let old = worker.lock().unwrap().ask_mcp_elicitation(Vec::new(), &tracer);
    let wake_count = std::cell::Cell::new(0);
    let wake = || wake_count.set(wake_count.get() + 1);
    let waiting = NativeQuestionWait {
        answer: Some(Box::pin(old.answers())),
        worker: &worker,
        wake_ui: &wake,
    };
    let current = worker.lock().unwrap().ask_mcp_elicitation(Vec::new(), &tracer);
    drop(waiting);
    assert!(worker.lock().unwrap().snapshot_pending_question_batch().is_some());
    assert_eq!(wake_count.get(), 0);
    worker
        .lock()
        .unwrap()
        .submit_question_batch_answer(Some(Vec::new()), &tracer);
    assert_eq!(futures_executor::block_on(current.answers()), Some(Vec::new()));
}

#[test]
fn dropping_a_native_question_wait_withdraws_its_abandoned_panel() {
    let worker = Mutex::new(WorkerRuntime::default());
    let tracer = Tracer::disabled();
    let asked = worker.lock().unwrap().ask_mcp_elicitation(Vec::new(), &tracer);
    let wake_count = std::cell::Cell::new(0);
    let wake = || wake_count.set(wake_count.get() + 1);
    let waiting = NativeQuestionWait {
        answer: Some(Box::pin(asked.answers())),
        worker: &worker,
        wake_ui: &wake,
    };
    drop(waiting);
    assert!(worker.lock().unwrap().snapshot_pending_question_batch().is_none());
    assert_eq!(wake_count.get(), 1);
}

#[test]
fn a_form_question_reaches_the_worker_and_its_answer_reaches_the_server() {
    let worker: Mutex<WorkerRuntime> = Mutex::new(WorkerRuntime::default());
    let tracer = Tracer::disabled();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let opener = trogonai_harness_host::NoUrlOpener;
    // Stands in for the person at the terminal: the surface the wake
    // reaches answers the batch the worker is now holding.
    let asked_questions: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let answer_tracer = Tracer::disabled();
    let wake_ui = || {
        let mut worker = worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(batch) = worker.snapshot_pending_question_batch() else {
            return;
        };
        asked_questions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(batch.entries.iter().map(|entry| entry.question.clone()));
        // A field with no options is typed into; an offered list is picked
        // from, and the review step's first option is the one that submits.
        let answers = batch
            .entries
            .iter()
            .map(|entry| {
                entry
                    .options
                    .first()
                    .map_or_else(|| "Ada".to_owned(), |option| option.label.clone())
            })
            .collect();
        worker.submit_question_batch_answer(Some(answers), &answer_tracer);
    };
    let responder = LiveHostInputResponder {
        urls: &opener,
        questions: NativeWorkerQuestioner {
            worker: &worker,
            wake_ui: &wake_ui,
            clock: &clock,
            timer: &timer,
            tracer: &tracer,
            cancel: &cancel,
        },
    };

    let answered = futures_executor::block_on(responder.respond(&form_origin(10_000), &one_field_form_required()))
        .expect("the answered form is a response");

    assert!(
        !asked_questions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty(),
        "the question must have been raised on the worker"
    );
    assert!(
        answered.contains("Ada"),
        "the typed answer must reach the server: {answered}"
    );
    assert!(
        worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_pending_question_batch()
            .is_none(),
        "an answered batch leaves nothing pending"
    );
}

#[test]
fn a_form_question_past_its_deadline_is_withdrawn_rather_than_left_on_screen() {
    let worker: Mutex<WorkerRuntime> = Mutex::new(WorkerRuntime::default());
    let tracer = Tracer::disabled();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let opener = trogonai_harness_host::NoUrlOpener;
    let wakes = Mutex::new(0_usize);
    let wake_ui = || {
        *wakes.lock().unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
    };
    let responder = LiveHostInputResponder {
        urls: &opener,
        questions: NativeWorkerQuestioner {
            worker: &worker,
            wake_ui: &wake_ui,
            clock: &clock,
            timer: &timer,
            tracer: &tracer,
            cancel: &cancel,
        },
    };

    let outcome = futures_executor::block_on(responder.respond(&form_origin(0), &one_field_form_required()));

    assert!(
        outcome.is_err(),
        "a question nobody answered before the deadline is a failure, not an answer"
    );
    assert!(
        worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_pending_question_batch()
            .is_none(),
        "the withdrawn batch must not outlive the asker"
    );
    assert_eq!(
        *wakes.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        2,
        "the surface is woken to raise the panel and again to take it down"
    );
}

/// The live TUI check's other abandonment: Ctrl-C / a cancelled turn, not
/// a deadline. `cancel_active_turn` sets the same token this responder
/// watches, so a question still on the worker has to come down rather than
/// outlive the turn that asked it.
#[test]
fn a_cancelled_turn_withdraws_the_question_rather_than_leaving_it_on_screen() {
    let worker: Mutex<WorkerRuntime> = Mutex::new(WorkerRuntime::default());
    let tracer = Tracer::disabled();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    cancel.cancel();
    let opener = trogonai_harness_host::NoUrlOpener;
    let wakes = Mutex::new(0_usize);
    let wake_ui = || {
        *wakes.lock().unwrap_or_else(std::sync::PoisonError::into_inner) += 1;
    };
    let responder = LiveHostInputResponder {
        urls: &opener,
        questions: NativeWorkerQuestioner {
            worker: &worker,
            wake_ui: &wake_ui,
            clock: &clock,
            timer: &timer,
            tracer: &tracer,
            cancel: &cancel,
        },
    };

    let outcome = futures_executor::block_on(responder.respond(&form_origin(10_000), &one_field_form_required()));

    assert!(
        matches!(outcome, Ok(ref answered) if answered.contains(r#""action":"cancel""#)),
        "a cancelled turn is a withdrawn question, not a filled form: {outcome:?}"
    );
    assert!(
        worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_pending_question_batch()
            .is_none(),
        "a cancelled turn must take the panel down"
    );
    assert_eq!(
        *wakes.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        2,
        "the surface is woken to raise the panel and again to take it down"
    );
}

fn url_origin(deadline_ms: i64) -> InputOrigin<'static> {
    InputOrigin {
        wire: trogonai_harness_mcp::elicitation::Wire::ModernMcp,
        server_name: "docs",
        operation: trogonai_harness_mcp::elicitation::Operation::ToolsCall("ask_url"),
        runtime_generation: 1,
        connection_generation: 1,
        client_generation: 1,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 1,
        deadline_ms,
        lifecycle_cancel_flag: None,
    }
}

fn url_required() -> InputRequired {
    InputRequired {
            input_requests_json: r#"{"url":{"method":"elicitation/create","params":{"mode":"url","message":"Authorize","url":"https://example.test/trogonai-live-check"}}}"#.to_owned(),
            ..InputRequired::default()
        }
}

/// URL consent uses the same worker batch the footer panel polls, then the
/// host opener. The first offered choice is "Open URL"; answering it has
/// to reach the launcher rather than stop at the panel.
#[test]
fn a_url_question_reaches_the_worker_and_opens_through_the_host() {
    let worker: Mutex<WorkerRuntime> = Mutex::new(WorkerRuntime::default());
    let tracer = Tracer::disabled();
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let cancel = CancelToken::new();
    let opener = RecordingUrlOpener::new(LaunchOutcome::Opened);
    let asked_questions: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let answer_tracer = Tracer::disabled();
    let wake_ui = || {
        let mut worker = worker.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(batch) = worker.snapshot_pending_question_batch() else {
            return;
        };
        asked_questions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(batch.entries.iter().map(|entry| entry.question.clone()));
        let answers = batch
            .entries
            .iter()
            .map(|entry| {
                entry
                    .options
                    .first()
                    .map_or_else(|| "Open URL".to_owned(), |option| option.label.clone())
            })
            .collect();
        worker.submit_question_batch_answer(Some(answers), &answer_tracer);
    };
    let responder = LiveHostInputResponder {
        urls: &opener,
        questions: NativeWorkerQuestioner {
            worker: &worker,
            wake_ui: &wake_ui,
            clock: &clock,
            timer: &timer,
            tracer: &tracer,
            cancel: &cancel,
        },
    };

    let answered = futures_executor::block_on(responder.respond(&url_origin(10_000), &url_required()))
        .expect("consenting to a URL is a response");

    let questions = asked_questions
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        questions
            .iter()
            .any(|question| { question.contains("example.test") && question.contains("Open it?") }),
        "the consent question has to name the host: {questions:?}"
    );
    assert_eq!(
        opener.asked(),
        vec!["https://example.test/trogonai-live-check".to_owned()],
        "accepting Open URL has to reach the host launcher"
    );
    assert!(
        answered.contains(r#""action":"accept""#),
        "an opened URL is an accept: {answered}"
    );
    assert!(
        worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot_pending_question_batch()
            .is_none(),
        "an answered URL consent leaves nothing pending"
    );
}

/// Regression test for the item-4 fix: on the headless `trogonai-agent ask` path,
/// `CallJudgement.dynamic` (`ask/tool_world.rs`) now answers the same
/// live question [`HeadlessMcpAdmission::has`] already answers for
/// classification, instead of the always-`false`
/// [`trogonai_harness_tooling::call_target::NoDynamicTools`] stub it carried before.
///
/// Proven through the real, unmodified production assembly: this test
/// invokes [`crate::ask::tool_world::assemble_ask_tool_world`] itself,
/// the same macro `ask/agent_deps.rs`'s
/// `process_queued_prompt_default` expands, and drives the resulting
/// [`AskToolWorld::ladder`] -- the real
/// [`trogonai_harness_agent::permission_ladder::TurnCallPermission`], reading the
/// real [`trogonai_harness_tooling::resolved_admission::ResolvedAdmission::outcome`]
/// -- rather than a hand-built stand-in for it. A deny rule naming the
/// selected MCP tool by its exact tool name (not in the fixed
/// `PermissionName::for_tool` table, so the category is the tool name
/// itself) must refuse the call.
///
/// Before the fix, `dynamic` was always `false`, so
/// `ResolvedAdmission::outcome`'s
/// `!is_registered() && !dynamic && !runs_command` branch returned
/// `ordinary_outcome` -- `Admitted { authority: Ordinary, .. }` -- before
/// the rule loop this test's deny rule lives in was ever reached. This
/// test is red on that admission, not on a compile error or an
/// unmatched rule; see `ask/tool_world.rs`'s own doc comment and this
/// crate's report to team-lead for the pre-fix run's exact output.
#[test]
fn a_deny_rule_naming_a_selected_mcp_tool_refuses_the_call() -> Result<(), run::ProcessQueuedPromptError> {
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: run::ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    deps.mcp_seams = Some(test_mcp_seams());
    deps.home_dir = Some(MemoryPrivateDir::new());
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));

    ctx.permission_mode = trogonai_harness_contracts::PermissionMode::Ask;

    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    *ctx.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);

    // The selection this test's subject presupposes. `HeadlessMcpCatalog`
    // is what writes this set in production, as `capability_search` and
    // `mcp_select_tool` hand a tool to the model; that write is covered
    // end to end by `ask/run.rs`'s
    // `a_model_reaches_an_mcp_tool_by_way_of_capability_search`, against a
    // scripted MCP server. It cannot be driven from here: this fixture's
    // runtime is hand-built, and the discovery pass a real catalog call
    // makes first replaces that hand-built catalog with what the (absent)
    // server publishes. Recorded directly so the subject stays the
    // ladder. Without it the ladder would be asked about a name no turn
    // ever selected, which `trogonai_harness_mcp::runtime::not_selected_output`, not the
    // rule loop, is what answers.
    ctx.selected_dynamic_mcp_tools.record("mcp__docs__search");

    // The deny rule under test: `mcp__docs__search` names no built-in
    // permission category, so `PermissionName::for_tool` (`other =>
    // other`, `trogonai_harness_permissions/src/rule.rs`) files it under its own exact
    // name, and this rule denies exactly that.
    //
    // Installed after the selection above, not before it: a rule that
    // denies every target for a tool is also what `RuleRevocation`
    // (`ask/bridge.rs`) reads to strike that tool out of discovery
    // altogether, so with this rule live from the start the search would
    // return nothing to select and the call would never reach the ladder
    // at all. A tool selected while no such rule was live is the
    // reachable path to the rule loop.
    ctx.permission_rules = PermissionRuleSet::new(vec![PermissionRule::new(
        "mcp__docs__search",
        "*",
        PermissionAction::Deny,
    )]);

    futures_executor::block_on(ctx.initialize_session_stores())
        .expect("a fresh in-memory session store initializes without error");
    assert!(
        ctx.tool_session_id().is_some(),
        "initialize_session_stores must open a writable session before \
             assemble_ask_tool_world! can build a tool_machine, or this test \
             proves nothing about the permission ladder"
    );

    let workspace_root = WorkspaceRoot::new(ctx.workspace_root.clone()).expect("an absolute test root");
    let access_scope = AccessScope::primary_only(workspace_root.clone());
    let config = RuntimeConfig::new(
        GatewayTarget::new(
            trogonai_harness_gateway::endpoint::ChatUrl::of(
                &trogonai_harness_gateway::endpoint::GatewayEndpoint::production(),
            ),
            1,
        ),
        ctx.cancel.clone(),
    );
    let route = PromptRoute {
        model: ModelId::new("model").expect("a static model id"),
        authorization: Credential::new("key").expect("a static credential").into(),
        credential_source: None,
    };
    let permission = PermissionSnapshot {
        mode: ctx.permission_mode,
    };
    let queued = QueuedPrompt::new("test prompt", route, permission);

    crate::ask::tool_world::assemble_ask_tool_world!(
        world,
        ctx: &ctx,
        config: &config,
        queued: &queued,
        workspace_root: &workspace_root,
        access_scope: &access_scope,
        login_shell: None,
    );

    let call = ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new("mcp__docs__search").expect("a static tool name"),
        "{}".to_owned(),
    );
    let unchanged = CallChange::none();
    let outcome = futures_executor::block_on(world.ladder.decide(&call, &unchanged, None, None, None))
        .expect("the ladder settles a call rather than failing the turn");

    // Checked against the specific `PolicyDenied` reason the rule loop's
    // own `RuleDecision::Deny` arm returns, not the looser
    // `PermissionRequired` the no-matching-rule fallback ladder also
    // produces for a dynamic MCP tool in `Ask` mode: a refusal for the
    // wrong reason would pass a bare `matches!(.., Refused { .. })` check
    // without the deny rule ever having been read.
    assert!(
        matches!(
            outcome,
            trogonai_harness_tooling::command_admission::PermissionOutcome::Refused {
                denial: trogonai_harness_contracts::DenialReason::PolicyDenied,
                ..
            }
        ),
        "a deny rule naming the selected MCP tool must refuse the call \
             specifically as PolicyDenied, not admit it on the Ordinary \
             authority the always-false NoDynamicTools stub produced before \
             the fix: {outcome:?}"
    );

    Ok(())
}

/// Companion to
/// [`a_deny_rule_naming_a_selected_mcp_tool_refuses_the_call`]: the same
/// selected MCP tool, the same real
/// [`crate::ask::tool_world::assemble_ask_tool_world`] assembly and the
/// same [`AskToolWorld::ladder`], but with the rule set to `Allow`
/// instead of `Deny`.
///
/// Without this test, a fix that made the rule loop refuse every dynamic
/// MCP call unconditionally (rather than actually reading the configured
/// action) would also turn the deny test green, since a wrongly-always-
/// refused call still refuses. This test rules that out: it must be
/// `Admitted`, so the rule loop's `RuleDecision::Allow` arm (a no-op that
/// lets `all_by_rule` carry the call to
/// `outcome_for_decision`/`ordinary_outcome`, `permission_outcome.rs`) is
/// what the ladder is actually reaching, for the identical tool name and
/// call that the deny test refuses. Together the two tests show the rule
/// check now runs -- and is honored either way -- for this MCP tool,
/// where before the fix it was never consulted at all.
#[test]
fn a_configured_allow_rule_admits_the_same_selected_mcp_tool_call() -> Result<(), run::ProcessQueuedPromptError> {
    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: run::ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    deps.mcp_seams = Some(test_mcp_seams());
    deps.home_dir = Some(MemoryPrivateDir::new());
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));

    ctx.permission_mode = trogonai_harness_contracts::PermissionMode::Ask;
    ctx.permission_rules = PermissionRuleSet::new(vec![PermissionRule::new(
        "mcp__docs__search",
        "*",
        PermissionAction::Allow,
    )]);

    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    *ctx.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);

    // The selection this test's subject presupposes. `HeadlessMcpCatalog`
    // is what writes this set in production, as `capability_search` and
    // `mcp_select_tool` hand a tool to the model; that write is covered
    // end to end by `ask/run.rs`'s
    // `a_model_reaches_an_mcp_tool_by_way_of_capability_search`, against a
    // scripted MCP server. It cannot be driven from here: this fixture's
    // runtime is hand-built, and the discovery pass a real catalog call
    // makes first replaces that hand-built catalog with what the (absent)
    // server publishes. Recorded directly so the subject stays the
    // ladder. Without it the ladder would be asked about a name no turn
    // ever selected, which `trogonai_harness_mcp::runtime::not_selected_output`, not the
    // rule loop, is what answers.
    ctx.selected_dynamic_mcp_tools.record("mcp__docs__search");

    futures_executor::block_on(ctx.initialize_session_stores())
        .expect("a fresh in-memory session store initializes without error");
    assert!(
        ctx.tool_session_id().is_some(),
        "initialize_session_stores must open a writable session before \
             assemble_ask_tool_world! can build a tool_machine, or this test \
             proves nothing about the permission ladder"
    );

    let workspace_root = WorkspaceRoot::new(ctx.workspace_root.clone()).expect("an absolute test root");
    let access_scope = AccessScope::primary_only(workspace_root.clone());
    let config = RuntimeConfig::new(
        GatewayTarget::new(
            trogonai_harness_gateway::endpoint::ChatUrl::of(
                &trogonai_harness_gateway::endpoint::GatewayEndpoint::production(),
            ),
            1,
        ),
        ctx.cancel.clone(),
    );
    let route = PromptRoute {
        model: ModelId::new("model").expect("a static model id"),
        authorization: Credential::new("key").expect("a static credential").into(),
        credential_source: None,
    };
    let permission = PermissionSnapshot {
        mode: ctx.permission_mode,
    };
    let queued = QueuedPrompt::new("test prompt", route, permission);

    crate::ask::tool_world::assemble_ask_tool_world!(
        world,
        ctx: &ctx,
        config: &config,
        queued: &queued,
        workspace_root: &workspace_root,
        access_scope: &access_scope,
        login_shell: None,
    );

    let call = ToolCall::local(
        ToolCallId::new("c1").expect("a static call id"),
        ToolName::new("mcp__docs__search").expect("a static tool name"),
        "{}".to_owned(),
    );
    let unchanged = CallChange::none();
    let outcome = futures_executor::block_on(world.ladder.decide(&call, &unchanged, None, None, None))
        .expect("the ladder settles a call rather than failing the turn");

    assert!(
        matches!(
            outcome,
            trogonai_harness_tooling::command_admission::PermissionOutcome::Admitted {
                authority: trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary,
                ..
            }
        ),
        "an allow rule naming the selected MCP tool must admit the call \
             on the Ordinary authority: {outcome:?}"
    );

    Ok(())
}

/// The recording half of the selection seam: a tool the headless catalog
/// actually hands the model is one
/// [`HeadlessMcpAdmission::is_available`] then answers `true` for, and a
/// name the same search never surfaced is one it answers `false` for.
///
/// The two ladder tests above record the selection directly, because
/// their hand-built runtimes cannot survive a real catalog call. This one
/// drives [`HeadlessMcpCatalog::search`] against a scripted MCP server
/// instead, so the write itself -- not just the read -- is measured, and
/// the shared handle is proven to carry one from the other across the two
/// separate construction sites (`ask/bridge.rs` builds the catalog,
/// `ask/tool_world.rs` the admission; both from the same `AskContext`).
#[test]
fn a_tool_the_headless_catalog_hands_the_model_is_one_the_ladder_can_see() {
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;

    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: run::ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    deps.mcp_seams = Some(scripted_mcp_seams(&[DESCRIBE, CATALOG]));
    deps.home_dir = Some(MemoryPrivateDir::new());
    let ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));

    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime
        .servers
        .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                name: "docs".to_owned(),
                transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                command: Some("server".to_owned()),
                required: false,
                enabled: true,
                ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
            },
        ));
    *ctx.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);

    let catalog = HeadlessMcpCatalog {
        seams: HeadlessMcpCallSeams::from_ctx(&ctx),
    };
    let admission = HeadlessMcpAdmission {
        seams: HeadlessMcpCallSeams::from_ctx(&ctx),
    };
    let name = trogonai_harness_types::ToolName::new("mcp_docs_read").expect("a static tool name");

    assert!(
        !futures_executor::block_on(trogonai_harness_tooling::call_target::DynamicToolCatalog::is_available(
            &admission, &name
        )),
        "nothing is selected before the catalog has handed anything over"
    );

    let found = futures_executor::block_on(catalog.search("mcp_docs_read", 5, Access::Unrestricted, None))
        .expect("the headless catalog answers a search");
    assert_eq!(
        found
            .selected_tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["mcp_docs_read"],
        "the scripted server publishes exactly the tool this search selects: {}",
        found.model_output
    );

    assert!(
        futures_executor::block_on(trogonai_harness_tooling::call_target::DynamicToolCatalog::is_available(
            &admission, &name
        )),
        "a tool the catalog selected must be one the permission ladder can see, \
             through the handle the two share"
    );
    assert!(
        !futures_executor::block_on(trogonai_harness_tooling::call_target::DynamicToolCatalog::is_available(
            &admission,
            &trogonai_harness_types::ToolName::new("mcp_docs_write").expect("a static tool name"),
        )),
        "a name the search never surfaced stays unselected, or the seam is answering \
             existence rather than selection"
    );
}

/// The recording half of the selection seam: a tool `mcp_select_tool` hands the
/// model by name is one
/// [`HeadlessMcpAdmission::is_available`] then answers `true` for, and a
/// name the same search never surfaced is one it answers `false` for.
///
/// The two ladder tests above record the selection directly, because
/// their hand-built runtimes cannot survive a real catalog call. This one
/// drives [`HeadlessMcpCatalog::schema_for`] against a scripted MCP server
/// instead, so the write itself -- not just the read -- is measured, and
/// the shared handle is proven to carry one from the other across the two
/// separate construction sites (`ask/bridge.rs` builds the catalog,
/// `ask/tool_world.rs` the admission; both from the same `AskContext`).
#[test]
fn a_tool_selected_by_name_from_the_headless_catalog_is_one_the_ladder_can_see() {
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;

    let config_deps = TestAskConfigDeps::new();
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: run::ProcessQueuedPromptFn<OfflineTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let mut deps = test_prompt_run_deps_with_process(process);
    deps.mcp_seams = Some(scripted_mcp_seams(&[DESCRIBE, CATALOG]));
    deps.home_dir = Some(MemoryPrivateDir::new());
    let ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));

    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime
        .servers
        .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
            trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                name: "docs".to_owned(),
                transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                command: Some("server".to_owned()),
                required: false,
                enabled: true,
                ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
            },
        ));
    *ctx.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(runtime);

    let catalog = HeadlessMcpCatalog {
        seams: HeadlessMcpCallSeams::from_ctx(&ctx),
    };
    let admission = HeadlessMcpAdmission {
        seams: HeadlessMcpCallSeams::from_ctx(&ctx),
    };
    let name = trogonai_harness_types::ToolName::new("mcp_docs_read").expect("a static tool name");

    assert!(
        !futures_executor::block_on(trogonai_harness_tooling::call_target::DynamicToolCatalog::is_available(
            &admission, &name
        )),
        "nothing is selected before the catalog has handed anything over"
    );

    let schema = futures_executor::block_on(catalog.schema_for("mcp_docs_read", Access::Unrestricted, None))
        .expect("the headless catalog answers a named lookup");
    assert!(
        matches!(schema, Some(ToolSchemaResult::Selected(_))),
        "the scripted server publishes the tool this lookup names: {schema:?}"
    );

    assert!(
        futures_executor::block_on(trogonai_harness_tooling::call_target::DynamicToolCatalog::is_available(
            &admission, &name
        )),
        "a tool the catalog handed over by name must be one the permission ladder can \
             see, through the handle the two share"
    );
    assert!(
        !futures_executor::block_on(trogonai_harness_tooling::call_target::DynamicToolCatalog::is_available(
            &admission,
            &trogonai_harness_types::ToolName::new("mcp_docs_write").expect("a static tool name"),
        )),
        "a name no lookup ever resolved stays unselected, or the seam is answering \
             existence rather than selection"
    );
}

/// The `output` a follow-up request's tool-result part carries for
/// `tool_call_id`, which is `PermissionDenied::to_json()` verbatim for a
/// denied call and an ordinary failure's `"error-text"` otherwise.
/// Mirrors `ask/run.rs`'s own private `denied_tool_result_output`, which
/// cannot be reused here because it is private to that module's tests.
fn denied_tool_result_output<'a>(body: &'a serde_json::Value, tool_call_id: &str) -> &'a serde_json::Value {
    body["prompt"]
        .as_array()
        .expect("a request body carries a prompt array")
        .iter()
        .find_map(|message| {
            message["content"]
                .as_array()?
                .iter()
                .find(|part| part["type"] == "tool-result" && part["toolCallId"] == tool_call_id)
        })
        .unwrap_or_else(|| panic!("no tool-result part for {tool_call_id:?} in request body: {body}"))
        .get("output")
        .unwrap_or_else(|| panic!("a tool-result part carries an output: {body}"))
}

/// A [`WriteFn`] that keeps everything written through it, so a test can
/// read what a run put on standard output or standard error. Mirrors
/// `ask/run.rs`'s own private `capturing_write`, which cannot be reused
/// here because it is private to that module's tests.
fn capturing_write() -> (WriteFn, Arc<Mutex<String>>) {
    let captured = Arc::new(Mutex::new(String::new()));
    let sink = Arc::clone(&captured);
    let write: WriteFn = Arc::new(move |text| {
        sink.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_str(text);
        Ok(())
    });
    (write, captured)
}

/// Seams over in-memory everything, with `attach` overridden to a
/// [`trogonai_harness_host::memory::ScriptedChild`] instead of [`test_mcp_seams`]'s
/// [`trogonai_harness_host::memory::OfflineTransport`]-backed default, so a connect
/// started from this run answers with `frames` rather than failing to
/// reach a child at all. Mirrors `ask/run.rs`'s own private
/// `scripted_mcp_seams`, which cannot be reused here because it is
/// private to that module's tests.
fn scripted_mcp_seams(frames: &[&str]) -> Rc<AskMcpSeams> {
    let home: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::new();
    let http: Arc<dyn trogonai_harness_host::HttpTransport> = Arc::new(OfflineTransport);
    let secrets: Arc<dyn SecretStore> = Arc::new(MemorySecretStore::new());
    let clock = FixedClock::new();
    let timer: Arc<dyn Timer> = Arc::new(FixedTimer::on(clock.clone()));
    let clock: Arc<dyn Clock> = Arc::new(clock);
    let entropy: Arc<dyn Entropy> = Arc::new(FixedEntropy::zeroed());
    let mut seams = AskMcpSeams::new(home, http, secrets, clock, timer, entropy, "0.0.0-test");
    let mut child = trogonai_harness_host::memory::ScriptedChild::new();
    for frame in frames {
        child = child.saying(format!("{frame}\n"));
    }
    seams.attach = Arc::new(child) as Arc<dyn trogonai_harness_host::ProcessAttach>;
    Rc::new(seams)
}

/// Built at the same layer as `ask/run.rs`'s
/// `a_web_fetch_call_a_permission_rule_denies_never_reaches_the_shipped_tool`
/// and
/// `a_shell_call_denied_by_a_real_rule_through_the_scripted_model_loop_carries_error_category_rejected_in_raw_stdout`:
/// a real scripted-transport model turn loop through
/// [`run::run_with_deps`] / `process_queued_prompt_default`, asserting on
/// `document["tool_calls"]` parsed out of the CLI's actual `--json`
/// stdout, not on the outgoing request body.
///
/// Clones `ask/run.rs`'s own
/// `a_model_reaches_an_mcp_tool_by_way_of_capability_search` fixture --
/// the same scripted "docs" server, the same `capability_search`
/// discovery step, the same `mcp_docs_read` dispatch name the search
/// surfaces -- with one change: no `--yolo`, so the call has to earn its
/// authority instead of `RuleGate::evaluate` short-circuiting before any
/// of it is read.
///
/// A headless Ask cannot acquire approval merely by discovering a tool.
/// Direct remembered calls now load a current permitted definition before
/// reaching the same permission ladder.
///
/// What this test pins is the rendered shape of such a refusal on the
/// headless path, end to end through the real turn loop: the model
/// selects `mcp_docs_read` by way of `capability_search`, the call is
/// refused because an `Ask` has no one to answer it on a headless run,
/// and the JSON the CLI emits reports `tool_calls[1]` as `"error"` with
/// no `command_result`, while the follow-up request carries an
/// `execution-denied` tool result. Nothing else measures that shape for
/// an MCP tool.
///
/// The rendered JSON's `error` key is absent for this denial, not
/// `error.category: "rejected"` the way the shell test asserts:
/// `append_tool_call_record`'s `is_shell` gate (`ask/tool_records.rs`)
/// nulls `error_category` for every non-shell tool, `mcp_docs_read`
/// included -- confirmed directly against that module's own
/// `a_denied_non_shell_call_writes_no_error_key_in_the_rendered_json`
/// rather than assumed from the shell test's comment about
/// `web_search`. So the only thing this test can and does assert about
/// the refused call is `status: "error"` and the absence of the `error`
/// key, the same shape
/// `a_web_fetch_call_a_permission_rule_denies_never_reaches_the_shipped_tool`
/// checks for its own non-shell denial.
///
/// All seven MCP frames the admitted-case fixture scripts are scripted
/// here too, unchanged: were the call dispatched rather than refused, it
/// would consume them exactly as the admitted-case test does, so this
/// test goes red on `tool_calls[1]["status"]` reading `"success"` rather
/// than on a starved scripted child.
#[test]
fn a_selected_mcp_tool_call_no_one_approved_never_reaches_the_shipped_tool() -> Result<(), run::ProcessQueuedPromptError>
{
    const DESCRIBE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;
    const CATALOG: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const SEARCH_REFRESH: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const VALIDATE_REFRESH: &str = r#"{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const CALL_REFRESH: &str = r#"{"jsonrpc":"2.0","id":4,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const CALL_REFRESH2: &str = r#"{"jsonrpc":"2.0","id":5,"result":{"tools":[{"name":"read","description":"Read a page from the docs server.","inputSchema":{"type":"object"}}]}}"#;
    const TOOL_CALL_ANSWER: &str =
        r#"{"jsonrpc":"2.0","id":6,"result":{"content":[{"type":"text","text":"{\"file\":\"reviewer.md\"}"}]}}"#;

    let search_call = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"capability_search\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"query\\\":\\\"mcp_docs_read\\\",\\\"server\\\":\\\"docs\\\"}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"capability_search\",\"input\":{\"query\":\"mcp_docs_read\",\"server\":\"docs\"}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let dynamic_call = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"c2\",\"toolName\":\"mcp_docs_read\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"c2\",\"delta\":\"{}\"}\n\n",
        "data: {\"type\":\"tool-input-end\",\"id\":\"c2\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"c2\",\"toolName\":\"mcp_docs_read\",\"input\":{}}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
        "data: [DONE]\n\n",
    );
    let follow_up = concat!(
        "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"a denial was reported back\"}\n\n",
        "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
        "data: [DONE]\n\n",
    );

    let transport = SharedScriptedTransport::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(search_call.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(dynamic_call.as_bytes()),
            )
            .answering(
                trogonai_harness_host::memory::ScriptedReply::new(200)
                    .header("content-type", "text/event-stream")
                    .body(follow_up.as_bytes()),
            ),
    );

    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|ctx, semantic, lifecycle, config, queued| {
            Box::pin(crate::ask::agent_deps::process_queued_prompt_default(
                ctx, semantic, lifecycle, config, queued,
            ))
        });
    let mut deps = crate::ask::test_fixtures::test_prompt_run_deps_scripted(transport.clone(), process);

    let home: Arc<dyn PrivateDirHandle> = MemoryPrivateDir::new();
    deps.home_dir = Some(Arc::clone(&home));
    deps.initialize_session_stores = Rc::new(|ctx| Box::pin(ctx.initialize_session_stores()));

    deps.mcp_seams = Some(scripted_mcp_seams(&[
        DESCRIBE,
        CATALOG,
        SEARCH_REFRESH,
        VALIDATE_REFRESH,
        CALL_REFRESH,
        CALL_REFRESH2,
        TOOL_CALL_ANSWER,
    ]));

    let load_startup_state: LoadStartupStateFn = Rc::new(|model, steps, _run| {
        let mut state = crate::ask::test_fixtures::test_present_key_saved_startup(model, steps);
        state.permission_mode = PermissionMode::Ask;
        Ok(state)
    });
    deps.load_startup_state = Rc::clone(&load_startup_state);
    deps.load_startup_state_with_auth_mode = load_startup_state;

    deps.load_mcp_runtime = Arc::new(|elicitation| {
        let mut runtime = McpRuntime::new(elicitation);
        runtime
            .servers
            .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::server_runtime::catalog::McpServerConfig {
                    name: "docs".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                    command: Some("server".to_owned()),
                    required: false,
                    enabled: true,
                    ..trogonai_harness_mcp::server_runtime::catalog::McpServerConfig::default()
                },
            ));
        Ok(Some(runtime))
    });

    let (write_stdout, stdout) = capturing_write();
    let (write_stderr, stderr) = capturing_write();
    deps.write_stdout = write_stdout;
    deps.write_stderr = write_stderr;

    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let resolver = config_deps.credential_resolver();

    let code = run::run_with_deps(
        &["--json".to_owned(), "what does the docs server offer".to_owned()],
        config_deps.config(&resolver),
        deps,
    )
    .unwrap_or_else(|error| {
        panic!(
            "the turn runs: {error}\nstderr: {}",
            stderr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_str()
        )
    });

    let raw_stdout = stdout.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    let raw_stderr = stderr.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    assert_eq!(code, 0, "stdout: {raw_stdout}\nstderr: {raw_stderr}");
    let document: serde_json::Value = serde_json::from_str(&raw_stdout)
        .unwrap_or_else(|error| panic!("the run wrote one JSON object: {error}\n{raw_stdout}"));

    let tool_calls = document["tool_calls"]
        .as_array()
        .expect("the result carries its tool calls");
    assert_eq!(
        tool_calls.len(),
        2,
        "both the search and the denied dynamic call should be recorded: {document}"
    );
    assert_eq!(tool_calls[0]["name"], "capability_search");
    assert_eq!(
        tool_calls[0]["status"], "success",
        "nothing stands in the way of capability_search, so it must still run to \
             completion: {document}"
    );
    assert_eq!(tool_calls[1]["name"], "mcp_docs_read");
    assert_ne!(
        tool_calls[1]["status"], "success",
        "an unapproved dynamic MCP call must stop short of the shipped server, not \
             dispatch and report success on the Ordinary authority the always-false \
             NoDynamicTools stub produced before the fix: {document}"
    );
    assert_eq!(
        tool_calls[1]["status"], "error",
        "a refused call is recorded the same way a tool-raised failure already is: \
             status \"error\": {document}"
    );
    assert!(
        tool_calls[1].get("error").is_none(),
        "mcp_docs_read is not shell, so the shipped --json output's tool-call entry must \
             carry no \"error\" key at all, matching ask/tool_records.rs's is_shell gate: \
             {document}"
    );
    assert!(
        tool_calls[1].get("command_result").is_none(),
        "a denied call carries no dispatch observations: {document}"
    );

    // `execution_result_from_dispatch` maps `ToolStatus::Denied` onto the
    // same `Failure` an ordinary error produces, so the checks above --
    // on their own -- establish only that dispatch never reached the
    // shipped tool, not that the permission ladder specifically is what
    // stopped it. A wrong or missing scripted frame would look identical
    // at this layer. This reads the actual follow-up request the model
    // was sent and confirms the one signal that only
    // `PermissionDenied::to_json()` writes, the same way
    // `a_web_fetch_call_a_permission_rule_denies_never_reaches_the_shipped_tool`
    // (`ask/run.rs`) does for its own tool.
    let third_request: serde_json::Value = serde_json::from_slice(
        transport.sent()[2]
            .body
            .as_deref()
            .expect("the follow-up request carries a body"),
    )
    .expect("the follow-up request body is JSON");
    let output = denied_tool_result_output(&third_request, "c2");
    assert_eq!(
        output["type"], "execution-denied",
        "a refusal gets its own output type, distinct both from an ordinary tool \
             failure's \"error-text\" and from the \"error-text\" an unselected tool's \
             not_selected_output carries; got: {output}"
    );
    assert!(
        trogonai_harness_contracts::failure::is_permission_denied(
            output["reason"]
                .as_str()
                .unwrap_or_else(|| panic!("a denial's reason is a string: {output}"))
        ),
        "the text sent to the model must itself be `PermissionDenied::to_json()`, not \
             merely something shaped like one; got: {output}"
    );

    Ok(())
}
