//! Unit tests for the `ask::subagent_child` module.

use std::cell::Cell;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::time::Duration;

use trogonai_harness_agent::compaction_trace::SessionTraceJournal;
use trogonai_harness_agent::diagnostics::SessionDiagnostics;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;
use trogonai_harness_agent::subagent_execution::turn_context::SessionWrite;
use trogonai_harness_agent::tool_runtime::ToolCallJournal;
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::durable_state::{
    ProviderAttempts, RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver};
use trogonai_harness_subagent::{AdmissionInput, OperationId};
use trogonai_harness_types::{ModelId, SessionId, TurnId, UnixMillis, WorkId};

use super::*;
use crate::ask::run::{self, AskContext, ProcessQueuedPromptFn};
use crate::ask::test_fixtures::{ScriptedAskConfigDeps, SharedScriptedTransport, test_prompt_run_deps_scripted};
use trogonai_harness_permissions::target::{CallTarget, CallTargets, TargetRole};
use trogonai_harness_permissions::{ApplyOutcome, ConfirmedDecision, ConfirmedRuleEvent, DisplayIdentity, SetRule};

pub(super) const ROOT: &str = "s1";
pub(super) const CHILD: &str = "child-1";

async fn unreachable_process_queued_prompt() -> Result<(), run::ProcessQueuedPromptError> {
    unreachable!("this test never runs a top-level prompt turn")
}

/// A resolver that refuses every root, the same stand-in
/// `trogonai_harness_acp::prompt::subagent_child::tests::NoHostAuthority` uses: host
/// authority is not what this test measures.
pub(super) struct NoHostAuthority;

impl HostResolver for NoHostAuthority {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Err(HostResolveError::Unavailable)
    }
}

/// An [`AskContext`] wired to a scripted gateway transport instead of
/// [`trogonai_harness_host::memory::OfflineTransport`], the same shape
/// `tool_machine::tests::with_ask_context` builds over the offline one,
/// kept local here for the same reason that one is: private to its own
/// module.
pub(super) fn with_scripted_ask_context<Body, Out>(transport: SharedScriptedTransport, body: Body) -> Out
where
    Body: FnOnce(&mut AskContext<'_, SharedScriptedTransport>) -> Out,
{
    let config_deps = ScriptedAskConfigDeps::new(transport.clone());
    let credential_resolver = config_deps.credential_resolver();
    let cfg = config_deps.config(&credential_resolver);
    let process: ProcessQueuedPromptFn<SharedScriptedTransport> =
        Rc::new(|_ctx, _sink, _lifecycle, _runtime_config, _prompt| {
            Box::pin(unreachable_process_queued_prompt())
                as Pin<Box<dyn std::future::Future<Output = Result<(), run::ProcessQueuedPromptError>>>>
        });
    let deps = test_prompt_run_deps_scripted(transport, process);
    let mut ctx = AskContext::new(cfg, deps, PathBuf::from("/w"));
    // `AskContext::new` defaults `api_key` to empty; `AskChild::run`
    // rejects an empty one through `Credential::new`, so a real (if
    // fake) key has to be set explicitly, unlike the offline fixture's
    // tests, which never reach that check.
    ctx.api_key = "rust-fixture-key".to_owned();
    body(&mut ctx)
}

/// Opens a real in-memory writable ROOT session on `ctx` -- the same
/// shape `tool_machine::tests::open_writable_session` builds, kept
/// local here for the same reason that one is: private to its own
/// module -- and returns the store it was opened in, so a CHILD
/// conversation session can be opened alongside it in the same store.
pub(super) fn open_writable_root_and_store(
    ctx: &AskContext<'_, SharedScriptedTransport>,
    host: &trogonai_harness_session::writable::SessionHost<'_>,
) -> trogonai_harness_session::store::SessionStore {
    #[derive(Debug)]
    struct NoMigration;

    #[async_trait::async_trait]
    impl trogonai_harness_session::migration::MigrationSettings for NoMigration {
        async fn for_workspace(
            &self,
            _workspace_root: &trogonai_harness_session::layout::WorkspaceRoot,
        ) -> trogonai_harness_session::DurableSessionPreferences {
            trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name"))
        }
    }

    let sessions = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let root = trogonai_harness_session::root::SessionsRoot::over(
        trogonai_harness_host::private_state::PrivateStore::new(sessions),
        "/home/ada",
        trogonai_harness_session::log_markers::OpenMode::Writable,
    );
    let workspace_root =
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root");
    let store = trogonai_harness_session::store::SessionStore::new(root, workspace_root.clone(), Arc::new(NoMigration));
    let state = trogonai_harness_session::DurableSessionState::new(
        SessionId::new(ROOT).expect("a session id"),
        workspace_root,
        UnixMillis::new(100),
        trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name")),
    );
    let wait = trogonai_harness_session::HeldCommitWait {
        within: Duration::from_secs(5),
        clock: Arc::clone(&ctx.clock),
        timer: Arc::clone(&ctx.timer),
        cancel: ctx.cancel.clone(),
    };

    let writable = futures_executor::block_on(trogonai_harness_session::start::start_writable_session(
        &store,
        state,
        &ctx.log_options,
        wait,
        host,
    ))
    .expect("a fresh in-memory root session starts writable");
    *ctx.writable.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(NativeWritableSession::from_conversation(writable));
    ctx.remember_tool_session_id_from_writable();

    store
}

/// Opens a CHILD conversation session in `store`, held open the way
/// [`TurnContext`] needs it -- mirroring
/// `trogonai_harness_acp::prompt::subagent_child::tests::store_and_opened_child`'s own
/// child half.
pub(super) fn open_child(
    store: &trogonai_harness_session::store::SessionStore,
    host: &trogonai_harness_session::writable::SessionHost<'_>,
) -> trogonai_harness_session::loaded_writable::LoadedWritableSession {
    open_child_at(store, host, "/w")
}

/// [`open_child`], with the child's session rooted at `root`, as an
/// isolated child's is at its worktree.
pub(super) fn open_child_at(
    store: &trogonai_harness_session::store::SessionStore,
    host: &trogonai_harness_session::writable::SessionHost<'_>,
    root: &str,
) -> trogonai_harness_session::loaded_writable::LoadedWritableSession {
    let workspace_root =
        trogonai_harness_session::layout::WorkspaceRoot::new(root).expect("an absolute workspace root");
    let state = trogonai_harness_session::DurableSessionState::new(
        SessionId::new(CHILD).expect("a session id"),
        workspace_root,
        UnixMillis::new(100),
        trogonai_harness_session::DurableSessionPreferences::new(ModelId::new("r-model").expect("a model name")),
    );
    let mut opened = futures_executor::block_on(store.root().start_conversation_session(
        state,
        &trogonai_harness_session::log::Options::default(),
        host,
    ))
    .expect("a fresh child session");
    futures_executor::block_on(
        trogonai_harness_session::start::attach_loaded_writable_child_capability(
            store.root().display_root(),
            &mut opened,
        ),
    )
    .expect("a child hold beside the session");
    opened
}

/// The exact SSE wire format a Vercel-AI-SDK-shaped gateway sends for a
/// turn that calls `grep_files` -- confirmed against
/// `trogonai_harness_gateway::stream`'s own
/// `a_tool_call_is_assembled_from_the_pieces_it_streamed_in`.
pub(super) const TOOL_CALL_TURN: &str = concat!(
    "data: {\"type\":\"tool-input-start\",\"id\":\"c1\",\"toolName\":\"grep_files\"}\n\n",
    "data: {\"type\":\"tool-input-delta\",\"id\":\"c1\",\"delta\":\"{\\\"pattern\\\":\\\"needle-phrase\\\"}\"}\n\n",
    "data: {\"type\":\"tool-input-end\",\"id\":\"c1\"}\n\n",
    "data: {\"type\":\"tool-call\",\"toolCallId\":\"c1\",\"toolName\":\"grep_files\",\"input\":{\"pattern\":\"needle-phrase\"}}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"tool-calls\"}}\n\n",
    "data: [DONE]\n\n",
);

/// The plain completion the child's second request gets back once the
/// tool result is folded in -- confirmed against `trogonai_harness_gateway::provider`'s
/// own `ONE_TURN`.
const COMPLETION_TURN: &str = concat!(
    "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    "data: [DONE]\n\n",
);

/// One `## Tool Calls` line, read back field by field the way
/// `write_tool_call_compact` (`trogonai_harness_composition/src/trace_report.rs`) writes
/// them -- `name=`, `outcome=`, `duration=`, `source=`, in that order --
/// rather than by substring: two renders that both carry a tool's name
/// can still disagree on what ran it, which is exactly the field a
/// `.contains()` check cannot tell apart.
struct ParsedCall {
    name: String,
    outcome: String,
    source: String,
}

fn field<'a>(line: &'a str, key: &str) -> &'a str {
    line.split(key)
        .nth(1)
        .unwrap_or_else(|| panic!("{line:?} carries no {key}"))
        .split(' ')
        .next()
        .unwrap_or_default()
        .trim_end()
}

fn parse_compact_call(line: &str) -> ParsedCall {
    ParsedCall {
        name: field(line, "name=").to_owned(),
        outcome: field(line, "outcome=").to_owned(),
        source: field(line, "source=").to_owned(),
    }
}

fn catalog_frames() -> Vec<String> {
    let tools: Vec<_> = (0..257)
        .map(|index| serde_json::json!({"name": format!("tool_{index}"), "inputSchema": {"type": "object"}}))
        .collect();
    let mut frames = vec![r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"1"}}}"#.to_owned()];
    for id in 1..8 {
        frames.push(serde_json::json!({"jsonrpc":"2.0","id":id,"result":{"tools":tools}}).to_string());
    }
    frames
}

fn mcp_seams_for_frames(
    ctx: &AskContext<'_, SharedScriptedTransport>,
    frames: &[String],
) -> (
    Rc<crate::ask::mcp_seams::AskMcpSeams>,
    trogonai_harness_host::memory::ScriptedChild,
) {
    let mut seams = crate::ask::mcp_seams::AskMcpSeams::new(
        MemoryPrivateDir::new(),
        Arc::new(OfflineTransport),
        Arc::new(trogonai_harness_host::memory::MemorySecretStore::new()),
        Arc::clone(&ctx.clock),
        Arc::clone(&ctx.timer),
        Arc::new(trogonai_harness_host::memory::FixedEntropy::zeroed()),
        "test",
    );
    let mut child = trogonai_harness_host::memory::ScriptedChild::new();
    for frame in frames {
        child = child.saying(format!("{frame}\n"));
    }
    seams.attach = Arc::new(child.clone());
    (Rc::new(seams), child)
}

fn attach_child(
    opened: &mut trogonai_harness_session::loaded_writable::LoadedWritableSession,
) -> trogonai_harness_subagent::configuration::Configuration {
    let mut configuration = trogonai_harness_subagent::configuration::Configuration::new(
        trogonai_harness_subagent::name::SubagentName::new("scout").expect("name"),
    );
    configuration.permission_mode = trogonai_harness_contracts::PermissionMode::Yolo;
    let record = trogonai_harness_subagent::control_store::Record {
        child_id: SessionId::new(CHILD).expect("child"),
        generation: 0,
        parent_id: Some(SessionId::new(ROOT).expect("parent")),
        mode: trogonai_harness_subagent::lifecycle::Mode::Persistent,
        configuration: configuration.clone(),
        state: trogonai_harness_subagent::lifecycle::State::Idle,
        archived_from: None,
        queue: vec![],
        events: vec![],
        operations: vec![],
        next_event_sequence: 1,
        notification_cursor: 0,
        events_evicted_through: 0,
        queue_evicted: false,
        legacy_replay_closed: false,
        model_replay_floor: 0,
        human_replay_floor: 0,
        model_epoch_high: 0,
        human_epoch_high: 0,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(1),
        worktree: None,
    };
    let capability = opened.child_capability().expect("child capability");
    futures_executor::block_on(
        trogonai_harness_subagent::control_store::Store::new(capability, record.child_id.clone()).save(&record),
    )
    .expect("attached child");
    configuration
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChildMcpScenario {
    Select,
    RevokePermission,
    ReplaceRuntime,
    RefreshCatalog,
    Unselected,
    Search,
    RemoveRuntime,
}

#[test]
fn a_child_admitted_with_257_mcp_tools_executes_a_real_dynamic_call() {
    run_large_catalog_child(ChildMcpScenario::Select);
}

#[test]
fn a_child_mcp_call_rejects_permission_revocation_while_the_runtime_is_leased() {
    run_large_catalog_child(ChildMcpScenario::RevokePermission);
}

#[test]
fn a_child_mcp_call_rejects_runtime_replacement_while_the_runtime_is_leased() {
    run_large_catalog_child(ChildMcpScenario::ReplaceRuntime);
}

#[test]
fn a_child_rejects_a_catalog_generation_changed_by_selection_refresh() {
    run_large_catalog_child(ChildMcpScenario::RefreshCatalog);
}

#[test]
fn a_child_cannot_execute_an_admitted_mcp_tool_without_selecting_it() {
    run_large_catalog_child(ChildMcpScenario::Unselected);
}

#[test]
fn a_child_capability_search_selects_and_executes_the_scoped_mcp_tool() {
    run_large_catalog_child(ChildMcpScenario::Search);
}

#[test]
fn a_child_mcp_call_rejects_reload_to_no_runtime_while_the_runtime_is_leased() {
    run_large_catalog_child(ChildMcpScenario::RemoveRuntime);
}

/// The checkpoint child turn `turn` leaves when the process dies before its MCP call has settled.
fn checkpoint_before_the_call(turn: TurnId) -> RecoveryCheckpoint {
    RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(turn.get()).expect("a child turn's number is never zero"),
        user: trogonai_harness_types::execution::UserTurn::new("call the admitted MCP tool"),
        assistant_source: trogonai_harness_session::durable::DurableBytes::new(""),
        execution: trogonai_harness_types::execution::ExecutionMemory::default(),
        cause: trogonai_harness_types::ModelRecoveryCause::NetworkInterrupted,
        action: trogonai_harness_types::ModelRecoveryAction::RetryingRequest,
        tool_state: RecoveryToolState::None,
        authority: trogonai_harness_session::TurnAuthority::new(
            trogonai_harness_types::ProviderId::Gateway,
            ModelId::new("model").expect("a model name"),
        ),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::restored(NonZeroUsize::new(3).expect("three"), 1, true)
            .expect("a budget that adds up"),
    }
}

/// The restart queues the rest of the turn as new work, so the key the server tells a repeat by
/// must come from the checkpoint and not from the work.
#[test]
fn a_child_mcp_call_rerun_from_its_checkpoint_reaches_the_server_under_the_same_key() {
    let first = run_child_mcp_turn(ChildMcpScenario::Select, "work-1", "execute", None).expect("a sent call");

    let resumed = run_child_mcp_turn(
        ChildMcpScenario::Select,
        "work-2",
        "execute",
        Some(checkpoint_before_the_call(first.turn)),
    )
    .expect("a sent call");
    assert_eq!(resumed, first);

    let other_turn = TurnId::new(first.turn.get() + 1);
    let other = run_child_mcp_turn(
        ChildMcpScenario::Select,
        "work-2",
        "execute",
        Some(checkpoint_before_the_call(other_turn)),
    )
    .expect("a sent call");
    assert_eq!(other.turn, other_turn);
    assert_ne!(
        other.key, first.key,
        "another turn's call with the same id is another call"
    );
}

/// The restart answers the interrupted call as possibly executed, so the child can only retry it
/// under a new id, and the server must still take the retry for the same action.
#[test]
fn a_child_mcp_call_repeated_under_a_new_id_keeps_the_interrupted_calls_key() {
    let first = run_child_mcp_turn(ChildMcpScenario::Select, "work-1", "execute", None).expect("a sent call");

    let tool = ToolName::new("mcp_docs_tool_256").expect("a tool name");
    let interrupted = ToolCallId::new("execute").expect("a call id");
    let mut checkpoint = checkpoint_before_the_call(first.turn);
    checkpoint.execution.tool_steps = vec![trogonai_harness_types::execution::ToolExecutionStep::new(
        vec![ToolCall::local(interrupted.clone(), tool.clone(), "{}".to_owned())],
        vec![trogonai_harness_types::PersistedToolResult::new(
            interrupted,
            tool,
            trogonai_harness_types::PersistedToolStatus::Failure,
            trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT,
        )],
    )];
    let repeated = run_child_mcp_turn(
        ChildMcpScenario::Select,
        "work-2",
        "execute-again",
        Some(checkpoint.clone()),
    )
    .expect("a sent call");
    assert_eq!(repeated, first);

    checkpoint.execution.tool_steps[0].tool_results[0].output = "the server's answer".to_owned();
    let another =
        run_child_mcp_turn(ChildMcpScenario::Select, "work-2", "execute-again", Some(checkpoint)).expect("a sent call");
    assert_eq!(another.turn, first.turn);
    assert_ne!(another.key, first.key, "a call after an answered one is another call");
}

/// The MCP call a child turn sent, as its server could tell it from others.
#[derive(Debug, PartialEq, Eq)]
struct SentMcpCall {
    turn: TurnId,
    key: String,
}

fn run_large_catalog_child(mutation: ChildMcpScenario) {
    run_child_mcp_turn(mutation, "r-work", "execute", None);
}

/// Runs one child turn for the queued work `work`, resuming `checkpoint` when there is one, and
/// returns the MCP call it sent under `call_id`, if `mutation` let it send one.
#[expect(
    clippy::arc_with_non_send_sync,
    reason = "Registry requires Arc for single-threaded MCP tools"
)]
fn run_child_mcp_turn(
    mutation: ChildMcpScenario,
    work: &str,
    call_id: &str,
    checkpoint: Option<RecoveryCheckpoint>,
) -> Option<SentMcpCall> {
    struct ChangingAuthority<'a> {
        base: crate::ask::bridge::AskSubagentAuthority<'a>,
        mcp: Arc<std::sync::Mutex<Option<trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime>>>,
        session: Arc<std::sync::Mutex<trogonai_harness_session::runtime::SessionRuntime>>,
        mutation: ChildMcpScenario,
        reads: Cell<usize>,
        wire: trogonai_harness_host::memory::ScriptedChild,
        seams: Rc<crate::ask::mcp_seams::AskMcpSeams>,
        fired: Cell<bool>,
        replacement_generation: Cell<u64>,
    }
    impl trogonai_harness_subagent::authority::HostResolver for ChangingAuthority<'_> {
        fn resolve(
            &self,
            root: &SessionId,
        ) -> Result<
            trogonai_harness_subagent::authority::HostAuthority,
            trogonai_harness_subagent::authority::HostResolveError,
        > {
            let leased = self
                .mcp
                .lock()
                .unwrap()
                .as_ref()
                .is_none_or(|runtime| runtime.servers.iter().any(|server| server.leased));
            if leased {
                self.reads.set(self.reads.get() + 1);
                // Selection and validation have completed before the final call lease.
                if !self.fired.get()
                    && matches!(
                        self.mutation,
                        ChildMcpScenario::RevokePermission
                            | ChildMcpScenario::ReplaceRuntime
                            | ChildMcpScenario::RemoveRuntime
                    )
                    && self
                        .wire
                        .written()
                        .iter()
                        .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
                        .any(|request| request["id"] == 4 && request["method"] == "tools/list")
                {
                    self.fired.set(true);
                    if self.mutation == ChildMcpScenario::RevokePermission {
                        let call = ToolCall::local(
                            ToolCallId::new("execute").unwrap(),
                            ToolName::new("mcp_docs_tool_256").unwrap(),
                            "{}".to_owned(),
                        );
                        let targets = CallTargets::one(TargetRole::Target, CallTarget::new("mcp_docs_tool_256"));
                        let key = trogonai_harness_tooling::permission_identity::call_rule_key(
                            &call,
                            trogonai_harness_tooling::permission_identity::CallSubject::Structured(&targets),
                        )
                        .unwrap();
                        let mut session = self.session.lock().unwrap();
                        let event = ConfirmedRuleEvent::Set(SetRule {
                            key,
                            display_identity: DisplayIdentity::new("mcp_docs_tool_256").unwrap(),
                            decision: ConfirmedDecision::Deny,
                            expected_generation: None,
                        });
                        let ApplyOutcome::Applied(next) = session.permissions().apply(&event) else {
                            panic!("confirmed revoke");
                        };
                        session.set_permissions(next);
                    } else if self.mutation == ChildMcpScenario::RemoveRuntime {
                        self.seams.replace_runtime(&self.mcp, None);
                    } else {
                        let replacement = trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime::new(
                            trogonai_harness_mcp::elicitation::Capabilities::default(),
                        );
                        self.replacement_generation.set(replacement.generation().get());
                        *self.mcp.lock().unwrap() = Some(replacement);
                    }
                }
            }
            self.base.resolve(root)
        }
    }
    fn tool_turn(name: &str, input: serde_json::Value, id: &str) -> String {
        let frames = [
            serde_json::json!({"type":"tool-input-start","id":id,"toolName":name}),
            serde_json::json!({"type":"tool-input-delta","id":id,"delta":input.to_string()}),
            serde_json::json!({"type":"tool-input-end","id":id}),
            serde_json::json!({"type":"tool-call","toolCallId":id,"toolName":name,"input":input}),
            serde_json::json!({"type":"finish","finishReason":{"unified":"tool-calls"}}),
        ];
        frames
            .iter()
            .map(|frame| format!("data: {frame}\n\n"))
            .collect::<String>()
            + "data: [DONE]\n\n"
    }
    let select_turn = tool_turn(
        "mcp_select_tool",
        serde_json::json!({"name":"mcp_docs_tool_256"}),
        "select",
    );
    let select_turn = if mutation == ChildMcpScenario::Search {
        tool_turn("capability_search", serde_json::json!({"query":"256"}), "select")
    } else {
        select_turn
    };
    let call_turn = tool_turn("mcp_docs_tool_256", serde_json::json!({}), call_id);
    let mut script = ScriptedTransport::new();
    if mutation != ChildMcpScenario::Unselected {
        script = script.answering(ScriptedReply::new(200).body(select_turn.as_bytes()));
    }
    let transport = SharedScriptedTransport::new(
        script
            .answering(ScriptedReply::new(200).body(call_turn.as_bytes()))
            .answering(ScriptedReply::new(200).body(COMPLETION_TURN.as_bytes())),
    );
    with_scripted_ask_context(transport, |ctx| {
        ctx.permission_mode = trogonai_harness_contracts::PermissionMode::Yolo;
        let journal = SessionTraceJournal::new(SessionDiagnostics::new());
        ctx.journal = Some(Arc::clone(&journal) as Arc<dyn ToolCallJournal>);
        ctx.deps
            .tool_registry
            .register(Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new()))
            .expect("selection tool");
        if mutation == ChildMcpScenario::Search {
            ctx.deps
                .tool_registry
                .register(Arc::new(
                    trogonai_harness_tools::capability_search::CapabilitySearchTool::new("/w/.managed-skills"),
                ))
                .expect("capability search tool");
        }
        let mut frames = catalog_frames();
        if mutation == ChildMcpScenario::RefreshCatalog {
            let mut changed: serde_json::Value = serde_json::from_str(&frames[2]).unwrap();
            changed["result"]["tools"]
                .as_array_mut()
                .unwrap()
                .push(serde_json::json!({"name":"new_tool", "inputSchema":{"type":"object"}}));
            frames[2] = changed.to_string();
        }
        // Validation and call refresh identical catalogs before committing the tool request.
        frames.truncate(5);
        frames.push(serde_json::json!({"jsonrpc":"2.0","id":5,"result":{"content":[{"type":"text","text":"child-mcp-answer"}]}}).to_string());
        let (seams, wire) = mcp_seams_for_frames(ctx, &frames);
        ctx.deps.mcp_seams = Some(seams.clone());
        let mut mcp = trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime::new(
            trogonai_harness_mcp::elicitation::Capabilities::default(),
        );
        mcp.servers
            .push(trogonai_harness_mcp::server_runtime::server::McpServer::configured(
                trogonai_harness_mcp::contract::ServerConfig {
                    name: "docs".to_owned(),
                    transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
                    command: Some("server".to_owned()),
                    enabled: true,
                    ..trogonai_harness_mcp::contract::ServerConfig::default()
                },
            ));
        *ctx.mcp.lock().unwrap() = Some(mcp);
        futures_executor::block_on(crate::ask::mcp_bridge::connect_servers_at_ask_startup(
            &crate::ask::mcp_bridge::HeadlessMcpCallSeams::from_ctx(ctx),
            crate::ask::mcp_bridge::AskStartupReach::EveryServer,
        ));
        let host = ctx.session_host();
        let store = open_writable_root_and_store(ctx, &host);
        let mut opened = open_child(&store, &host);
        let configuration = attach_child(&mut opened);
        let authority = ChangingAuthority {
            base: crate::ask::bridge::AskSubagentAuthority::new(ctx),
            mcp: Arc::clone(&ctx.mcp),
            session: Arc::clone(&ctx.session),
            mutation,
            reads: Cell::new(0),
            wire,
            seams,
            fired: Cell::new(false),
            replacement_generation: Cell::new(0),
        };
        let resolver = trogonai_harness_subagent::authority::Resolver::new(&store, &authority);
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
            SessionId::new(ROOT).expect("root"),
            &authority,
            &start,
        ));
        runner.bind_shared(&runtime);
        let request = trogonai_harness_subagent::execution::capture::CaptureRequest {
            child_id: SessionId::new(CHILD).expect("child"),
            parent_id: SessionId::new(ROOT).expect("root"),
            source_id: SessionId::new(ROOT).expect("source"),
            configuration,
            preferences: trogonai_harness_subagent::execution::preferences::TurnPreferences {
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("model").expect("model"),
                effort: trogonai_harness_types::ReasoningEffort::Auto,
            },
        };
        let admission = futures_executor::block_on(runtime.capture_admission(&request))
            .expect("a real production capture admits 257 aliases");
        assert_eq!(admission.integration_names.len(), 257);
        let write = SessionWrite {
            options: &trogonai_harness_session::log::Options::default(),
            host: &host,
        };
        if let Some(checkpoint) = checkpoint {
            let mut interrupted =
                TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled())).expect("the interrupted turn");
            futures_executor::block_on(interrupted.set_recovery_checkpoint(checkpoint)).expect("a kept checkpoint");
        }
        let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
            .expect("turn")
            .with_live_authority(&resolver)
            .for_child(SessionId::new(CHILD).expect("child"))
            .running_work(WorkId::new(work).expect("work"));
        let message = QueuedMessage::new(
            OperationId::new(work).expect("work"),
            SessionId::new(ROOT).expect("root"),
            "call the admitted MCP tool",
            UnixMillis::new(1),
        );
        let outcome =
            futures_executor::block_on(runner.run(&mut turn, message, admission, &CancelToken::new(), &mut None));
        assert_eq!(outcome, Ok(RunOutcome::Completed));
        if matches!(
            mutation,
            ChildMcpScenario::RevokePermission | ChildMcpScenario::ReplaceRuntime | ChildMcpScenario::RemoveRuntime
        ) {
            assert!(
                authority.fired.get(),
                "the actual in-flight authority mutation must execute"
            );
        }
        let diagnostics = journal.lock();
        let calls = diagnostics.tool_calls();
        let committed_calls: Vec<_> = authority
            .wire
            .written()
            .iter()
            .filter_map(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
            .filter(|request| request["method"] == "tools/call")
            .collect();
        if matches!(mutation, ChildMcpScenario::Select | ChildMcpScenario::Search) {
            assert_eq!(committed_calls.len(), 1, "one real MCP request must commit");
            assert_eq!(committed_calls[0]["params"]["name"], "tool_256");
        } else {
            assert!(
                committed_calls.is_empty(),
                "a refused call must not commit protocol bytes: {committed_calls:?}"
            );
        }
        if mutation == ChildMcpScenario::Unselected {
            assert!(calls.is_empty(), "unselected MCP call must not execute");
            assert!(
                format!("{:?}", turn.session_runtime().snapshot_history())
                    .contains("Unsupported tool: mcp_docs_tool_256")
            );
            return None;
        }
        if mutation == ChildMcpScenario::RefreshCatalog {
            assert_eq!(calls.len(), 1);
            assert!(format!("{:?}", calls[0]).contains("AuthorityChanged"));
            assert!(
                format!("{:?}", turn.session_runtime().snapshot_history())
                    .contains("Unsupported tool: mcp_docs_tool_256")
            );
            return None;
        }
        assert_eq!(
            calls.len(),
            2,
            "history: {:?}",
            turn.session_runtime().snapshot_history()
        );
        assert!(
            format!("{:?}", calls[0]).contains("outcome: Succeeded"),
            "selection must complete before mutation: {:?}",
            calls[0]
        );
        if matches!(mutation, ChildMcpScenario::Select | ChildMcpScenario::Search) {
            assert!(
                format!("{:?}", calls[1]).contains("child-mcp-answer"),
                "the actual MCP answer must reach the child: {:?}",
                calls[1]
            );
        } else {
            assert!(
                authority.fired.get(),
                "mutation must happen during a real lease, reads {}",
                authority.reads.get()
            );
            assert!(
                !format!("{:?}", calls[1]).contains("child-mcp-answer"),
                "revoked call must not commit: {:?}",
                calls[1]
            );
            assert!(format!("{:?}", calls[1]).contains("ToolFailed"));
            if mutation == ChildMcpScenario::RemoveRuntime {
                assert!(
                    ctx.mcp.lock().unwrap().is_none(),
                    "reload to no runtime must not restore the old lease"
                );
            }
            if mutation == ChildMcpScenario::ReplaceRuntime {
                assert_eq!(
                    ctx.mcp.lock().unwrap().as_ref().unwrap().generation().get(),
                    authority.replacement_generation.get(),
                    "stale lease return must preserve replacement"
                );
            }
        }
        committed_calls.first().map(|call| SentMcpCall {
            turn: turn.turn_id(),
            key: call["params"]["_meta"]["live.trogon/idempotencyKey"]
                .as_str()
                .expect("an idempotency key")
                .to_owned(),
        })
    })
}

/// Before this row's fix, `ToolWorld::journal` at [`AskChild::run`]
/// (above) hardcoded `journal: None` on every child call, so a native
/// subagent's own tool calls -- reached only through this file, since a
/// native subagent is not headless like `trogonai-agent ask` and not ACP like
/// `trogonai-harness-acp`'s two out-of-scope sites
/// (`trogonai_harness_acp/src/prompt/tool_machine.rs:68`,
/// `trogonai_harness_acp/src/prompt/subagent_child.rs:294`, both left `journal: None`
/// deliberately) -- left no trace in a `/trace` report at all, even
/// though `build_trace_report`'s only two production callers
/// (`entry/mod.rs:4393`, `entry/mod.rs:12605`) are both native-only.
///
/// Modeled on `tool_machine::tests::
/// a_native_turns_tool_call_names_itself_in_the_rendered_trace_report_not_just_the_recorded_journal`,
/// adapted to drive a whole child turn -- scripted gateway replies
/// through [`AskChild::run`] itself, the same [`ChildRunner`] a native
/// subagent's turn actually runs on -- rather than one bare
/// `execute_tool_call`, and asserting on `build_trace_report`'s own
/// rendered text, not the journal's `tool_calls()` ring directly.
///
/// Attribution was the half this test could not assert when it was first written: `TracedToolCall::by` is the only way a call's line reads `source=subagent#...` rather than `source=parent`, and it had no production caller, so a child's call rendered exactly like a top-level one. `ToolMachine::subagent`, set at `trogonai_harness_agent/src/subagent_adapter.rs`'s machine from the ordinal that run draws once per child turn out of `Tracer::next_subagent`, and read by that crate's `journal()` helper, is what closes it, and the `source=` assertion below is what holds it closed.
///
/// Counterfactuals, both checked by running them: reverting
/// `journal: self.ctx.journal.as_deref()` (above) back to
/// `journal: None` turns this red at `after_section`, which falls back
/// to the same `(none recorded)` placeholder `before_section` already
/// carries, because nothing was ever handed a journal to record into;
/// reverting `subagent: Some(subagent_ordinal)` at that machine back
/// to `subagent: None` turns the `source=` assertion red with
/// `left: "parent", right: "subagent#1"`, leaving every other
/// assertion here green.
#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_native_subagents_tool_call_names_itself_in_the_rendered_trace_report_not_just_the_recorded_journal() {
    let transport = SharedScriptedTransport::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(TOOL_CALL_TURN.as_bytes()))
            .answering(ScriptedReply::new(200).body(COMPLETION_TURN.as_bytes())),
    );

    with_scripted_ask_context(transport, |ctx| {
        let journal = SessionTraceJournal::new(SessionDiagnostics::new());
        ctx.journal = Some(Arc::clone(&journal) as Arc<dyn ToolCallJournal>);
        // The scripted transport asks the model to call `grep_files`; an
        // empty registry (this fixture's default) would make
        // `resolve_dispatch_prelude` reject it as unsupported before the
        // call ever reaches the dispatcher `execute_tool_call`/`journal`
        // run through, well short of proving anything about the journal
        // wiring this test exists to check. The shipped registry
        // with the real file-tool components is what production populates
        // `RunDeps.tool_registry` with (see `entry/mod.rs`); using it here
        // lets the call resolve and dispatch for real rather than
        // papering over the gap with a fake registration.
        // `ToolContext.host` (`AskContext::tool_machine`) is
        // `deps.host.clone()`, which the scripted fixture otherwise
        // builds over an empty `MemoryFileSystem` -- so `grep_files`
        // would find nothing to match no matter how it resolved. A file
        // under the workspace root gives the call a real, positive
        // result rather than an incidental zero-match one, so
        // `outcome=succeeded` below is the call actually finding what it
        // was asked to find, not merely not erroring. The AI gateway
        // traffic goes through `cfg.gateway_provider`, not this host, so
        // swapping its transport for `OfflineTransport` cannot affect
        // the scripted turns this test drives.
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
        .with_directories(memory as Arc<dyn trogonai_harness_host::DirectoryTree>)
        .build();

        let host = ctx.session_host();
        let store = open_writable_root_and_store(ctx, &host);
        let mut opened = open_child(&store, &host);

        let render_report = || -> String {
            let diagnostics = journal.lock();
            trogonai_harness_composition::trace_report::build_trace_report(
                std::time::UNIX_EPOCH,
                &trogonai_harness_composition::trace_report::Summary {
                    version: "test",
                    revision: "",
                    platform: "test",
                    build: "test",
                    model: "rust-model",
                    fast_mode: false,
                    permission_mode: "ask",
                    sandbox: "none",
                    workspace: "test-workspace",
                },
                &diagnostics,
                trogonai_harness_composition::trace_report::Sections::default(),
            )
        };

        let before = render_report();
        assert!(
            !before.contains("name=grep_files"),
            "a fresh session must not already show this call anywhere in its /trace \
                 report: {before}"
        );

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

        let write = SessionWrite {
            options: &trogonai_harness_session::log::Options::default(),
            host: &host,
        };
        let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
            .expect("a turn over a fresh child session")
            .running_work(WorkId::new("r-work").expect("a work id"));
        let mut communication = None;

        let admission = AdmissionSnapshot::captured(AdmissionInput::new(ROOT, CHILD, "model"))
            .expect("a parent, a source and a model is enough");

        let message = QueuedMessage::new(
            OperationId::new("r-work").expect("an operation name"),
            SessionId::new(ROOT).expect("a session id"),
            "do the thing",
            UnixMillis::new(1),
        );

        let outcome = futures_executor::block_on(runner.run(
            &mut turn,
            message,
            admission,
            &CancelToken::new(),
            &mut communication,
        ));
        assert_eq!(
            outcome,
            Ok(RunOutcome::Completed),
            "a scripted turn that calls a tool and then finishes must complete cleanly: \
                 {outcome:?}"
        );

        let after = render_report();

        // Split each report at the `## Tool Calls` section so the
        // prefix and suffix around it can be compared byte for byte, as
        // `tool_machine`'s own test does.
        fn split(report: &str) -> (&str, &str, &str) {
            const HEADER: &str = "## Tool Calls";
            const NEXT_HEADER: &str = "## Subagents";
            let header_at = report
                .find(HEADER)
                .expect("build_trace_report always writes the Tool Calls header");
            let next_at = report[header_at..]
                .find(NEXT_HEADER)
                .map(|offset| header_at + offset)
                .expect("Subagents always follows Tool Calls");
            (&report[..header_at], &report[header_at..next_at], &report[next_at..])
        }
        let (before_prefix, before_section, before_suffix) = split(&before);
        let (after_prefix, after_section, after_suffix) = split(&after);

        assert_eq!(
            before_prefix, after_prefix,
            "driving a child turn must not change anything before the Tool Calls section"
        );
        assert_eq!(
            before_suffix, after_suffix,
            "driving a child turn must not change anything after the Tool Calls section"
        );
        assert!(
            before_section.contains("(none recorded)"),
            "the pre-call report's own Tool Calls section must be the empty placeholder: \
                 {before_section}"
        );

        let call_line = after_section
            .lines()
            .find(|line| line.contains("name=grep_files"))
            .unwrap_or_else(|| {
                panic!(
                    "the rendered /trace report must name the call a native subagent just \
                         made, not just an empty Tool Calls section: {after_section}"
                )
            });
        let parsed = parse_compact_call(call_line);
        assert_eq!(parsed.name, "grep_files");
        assert_eq!(
            parsed.outcome, "succeeded",
            "the child's call must be recorded as having actually run: {call_line}"
        );
        assert_eq!(
            parsed.source, "subagent#1",
            "a child's own call must be attributed to the child, not read as the parent's: \
                 {call_line}"
        );
    });
}

struct VisionCatalog;

impl trogonai_harness_gateway::CapabilityResolver for VisionCatalog {
    fn available(&self, model: &ModelId) -> trogonai_harness_gateway::Capabilities {
        let metadata = trogonai_harness_gateway::GatewayMetadata {
            features: trogonai_harness_gateway::ModelFeatures {
                vision: true,
                file_input: true,
                ..Default::default()
            },
            ..Default::default()
        };
        trogonai_harness_gateway::Capabilities::resolve(model.as_str(), Some(&metadata))
    }

    fn resolve(
        &self,
        model: &ModelId,
    ) -> Result<trogonai_harness_gateway::Capabilities, trogonai_harness_gateway::CancelledError> {
        Ok(self.available(model))
    }
}

/// Drives one child turn whose `read_file` call attaches a PNG, under the
/// parent's capability resolver, and returns the follow-up request body.
fn child_follow_up_after_reading_an_image(
    parent: Box<dyn trogonai_harness_gateway::CapabilityResolver>,
) -> serde_json::Value {
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
    let read_turn = [
        serde_json::json!({"type":"tool-input-start","id":"r1","toolName":"read_file"}),
        serde_json::json!({"type":"tool-input-delta","id":"r1","delta":"{\"path\":\"pic.png\"}"}),
        serde_json::json!({"type":"tool-input-end","id":"r1"}),
        serde_json::json!({"type":"tool-call","toolCallId":"r1","toolName":"read_file","input":{"path":"pic.png"}}),
        serde_json::json!({"type":"finish","finishReason":{"unified":"tool-calls"}}),
    ]
    .iter()
    .map(|frame| format!("data: {frame}\n\n"))
    .collect::<String>()
        + "data: [DONE]\n\n";
    let transport = SharedScriptedTransport::new(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(read_turn.as_bytes()))
            .answering(ScriptedReply::new(200).body(COMPLETION_TURN.as_bytes())),
    );
    with_scripted_ask_context(transport.clone(), |ctx| {
        ctx.capability_resolver = parent;
        ctx.permission_mode = trogonai_harness_contracts::PermissionMode::Yolo;
        let memory = Arc::new(MemoryFileSystem::new().with_bytes("/w/pic.png", PNG));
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
        .with_directories(memory as Arc<dyn trogonai_harness_host::DirectoryTree>)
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
        let write = SessionWrite {
            options: &trogonai_harness_session::log::Options::default(),
            host: &host,
        };
        let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
            .expect("a turn over a fresh child session")
            .running_work(WorkId::new("r-work").expect("a work id"));
        let mut admission = AdmissionSnapshot::captured(AdmissionInput::new(ROOT, CHILD, "child-model"))
            .expect("a parent, a source and a model is enough");
        admission.permission_mode = trogonai_harness_contracts::PermissionMode::Yolo;
        let message = QueuedMessage::new(
            OperationId::new("r-work").expect("an operation name"),
            SessionId::new(ROOT).expect("a session id"),
            "look at pic.png",
            UnixMillis::new(1),
        );
        let outcome =
            futures_executor::block_on(runner.run(&mut turn, message, admission, &CancelToken::new(), &mut None));
        assert_eq!(outcome, Ok(RunOutcome::Completed));
    });
    let sent = transport.sent();
    assert_eq!(sent.len(), 2, "one read turn and one follow-up");
    serde_json::from_slice(sent[1].body.as_deref().expect("a request body")).expect("a JSON request body")
}

fn file_parts(body: &serde_json::Value) -> Vec<&serde_json::Value> {
    body["prompt"]
        .as_array()
        .expect("a prompt")
        .iter()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter(|part| part["type"] == "file")
        .collect()
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_sees_tool_images_when_its_parent_resolves_native_vision() {
    let body = child_follow_up_after_reading_an_image(Box::new(VisionCatalog));
    let files = file_parts(&body);
    assert_eq!(files.len(), 1, "{body}");
    assert_eq!(files[0]["mediaType"], "image/png");
    assert!(!body.to_string().contains("native image support is unconfirmed"));
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_child_withholds_tool_images_when_its_parent_has_not_confirmed_vision() {
    let body = child_follow_up_after_reading_an_image(Box::new(
        trogonai_harness_gateway::capability_cache::CatalogCapabilities::new(),
    ));
    assert!(file_parts(&body).is_empty(), "{body}");
    assert!(body.to_string().contains("native image support is unconfirmed"));
}
