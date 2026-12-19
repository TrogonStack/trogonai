use std::rc::Rc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::{DenialReason, PermissionDecision, PermissionGate, ToolSpec};
use trogonai_harness_contracts::{PermissionTarget, Tool};
use trogonai_harness_host::NoSecretStore;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, OfflineTransport};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::{DurableSessionPreferences, DurableSessionState};
use trogonai_harness_types::{EffortName, ModeId, ReasoningEffort, SessionId, ToolCallId, ToolName};

use crate::active_session::SessionLog;
use crate::fixture::{Collected, active_session, server_state_writing};
use crate::history_turn_committer::NoCommitter;
use crate::jsonrpc::RequestId;
use crate::mcp_session_seams::McpSessionSeams;
use crate::prompt::context::CapturedTurnPolicy;
use crate::prompt_seam::PromptRequest;
use crate::server::ServerHost;

use super::*;

fn dispatched() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn turn() -> AcpContext<OfflineTransport> {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()))
}

/// A turn over a real writable session, in place of [`turn`]'s absent
/// one, so a call built against it has somewhere to build a tool-result
/// store from.
fn writable_turn() -> AcpContext<OfflineTransport> {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(writable_native_session(&state.host));
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()))
}

fn call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new("read_file").expect("a tool name"),
        "{}".to_owned(),
    )
}

#[test]
fn admitted_call_authority_covers_only_the_same_session_call_tool_and_arguments() {
    let turn = turn();
    let call = call();
    let mut parts = turn.tool_machine(&call);
    let rules = RuleGate::new(trogonai_harness_permissions::rule::PermissionRuleSet::default());
    let rules = Arc::new(rules);
    let dispatcher = Dispatcher::new(trogonai_harness_tooling::Registry::new(), rules.clone())
        .admitting(&turn.session_id().clone(), &call);
    let gate = dispatcher.gate();
    let mut spec = ToolSpec {
        name: call.name.clone(),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::ToolName,
        risk: trogonai_harness_contracts::ToolRisk::Reversible,
        permission_category: None,
    };
    let empty = serde_json::json!({});
    let allows = |spec: &ToolSpec, arguments: &serde_json::Value, context: &ToolContext| {
        matches!(
            block_on(gate.evaluate(spec, true, arguments, context)),
            PermissionDecision::Allow { .. }
        )
    };
    assert!(allows(&spec, &empty, &parts.context));
    assert!(!allows(&spec, &serde_json::json!({"changed":true}), &parts.context));
    parts.context.call_id = ToolCallId::new("other-call").unwrap();
    assert!(!allows(&spec, &empty, &parts.context));
    parts.context.call_id = call.id;
    parts.context.session_id = SessionId::new("other-session").unwrap();
    assert!(!allows(&spec, &empty, &parts.context));
    parts.context.session_id = turn.session_id().clone();
    spec.name = ToolName::new("other-tool").unwrap();
    assert!(!allows(&spec, &empty, &parts.context));
    spec.name = call.name;
    parts.context.cancel.cancel();
    assert!(!allows(&spec, &empty, &parts.context));
}

/// A host `write_file` carries a path target and no typed mutation
/// preparer on the dispatcher's gate, so the rules alone can only refuse
/// it for want of an approval. The turn already asked and was answered,
/// and that answer is what admits the call.
#[test]
fn admitted_call_authority_covers_a_path_targeted_write_the_turn_answered_for() {
    let turn = turn();
    let arguments = serde_json::json!({"path": "src/lib.rs", "content": "fn main() {}"});
    let call = ToolCall::local(
        ToolCallId::new("call-write").expect("a call id"),
        ToolName::new("write_file").expect("a tool name"),
        arguments.to_string(),
    );
    let parts = turn.tool_machine(&call);
    let rules = RuleGate::new(trogonai_harness_permissions::rule::PermissionRuleSet::default());
    let rules = Arc::new(rules);
    let dispatcher = Dispatcher::new(trogonai_harness_tooling::Registry::new(), rules.clone())
        .admitting(&turn.session_id().clone(), &call);
    let gate = dispatcher.gate();
    let spec = ToolSpec {
        name: call.name,
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::PathCreateParent,
        risk: trogonai_harness_contracts::ToolRisk::Reversible,
        permission_category: None,
    };

    assert!(matches!(
        block_on(rules.evaluate(&spec, true, &arguments, &parts.context)),
        PermissionDecision::Deny {
            denial: DenialReason::PermissionRequired,
            ..
        }
    ));
    assert!(matches!(
        block_on(gate.evaluate(&spec, true, &arguments, &parts.context)),
        PermissionDecision::Allow { .. }
    ));
    assert!(!matches!(
        block_on(gate.evaluate(
            &spec,
            true,
            &serde_json::json!({"path": "src/other.rs", "content": "fn main() {}"}),
            &parts.context
        )),
        PermissionDecision::Allow { .. }
    ));
}

#[test]
fn admitted_call_authority_preserves_explicit_policy_denials() {
    let turn = turn();
    let call = call();
    let parts = turn.tool_machine(&call);
    let rules = RuleGate::new(trogonai_harness_permissions::rule::PermissionRuleSet::new(vec![
        trogonai_harness_permissions::rule::PermissionRule::new(
            "*",
            "*",
            trogonai_harness_contracts::PermissionAction::Deny,
        ),
    ]));
    let rules = Arc::new(rules);
    let dispatcher = Dispatcher::new(trogonai_harness_tooling::Registry::new(), rules.clone())
        .admitting(&turn.session_id().clone(), &call);
    let gate = dispatcher.gate();
    let spec = ToolSpec {
        name: call.name,
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: PermissionTarget::ToolName,
        risk: trogonai_harness_contracts::ToolRisk::Reversible,
        permission_category: None,
    };
    assert!(matches!(
        block_on(gate.evaluate(&spec, true, &serde_json::json!({}), &parts.context)),
        PermissionDecision::Deny {
            denial: DenialReason::PolicyDenied,
            ..
        }
    ));
}

/// A [`McpSessionSeams`] with no real credential backend behind it, for a
/// test session that never actually reaches a server.
///
/// Mirrors [`crate::fixture::mcp_session_seams`], which this test module
/// cannot reach directly.
fn mcp_session_seams() -> McpSessionSeams {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let http = Arc::new(OfflineTransport);
    McpSessionSeams {
        credentials: CredentialStore::new(
            PrivateStore::new(MemoryPrivateDir::new()),
            Arc::new(NoSecretStore),
            Arc::new(clock.clone()),
            Arc::new(timer.clone()),
        ),
        authorizer: Authorizer::new(http, Arc::new(clock), Arc::new(timer), Arc::new(FixedEntropy::zeroed())),
        credential_budget: Duration::from_secs(1),
        limits: Limits::default(),
        app_version: "test".to_owned(),
    }
}

fn initial_state() -> DurableSessionState {
    DurableSessionState::new(
        SessionId::new("s1").expect("a session id"),
        trogonai_harness_session::layout::WorkspaceRoot::new("/w").expect("an absolute workspace root"),
        trogonai_harness_types::UnixMillis::new(100),
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: trogonai_harness_types::ModelId::new("r-model").expect("a model name"),
            effort: ReasoningEffort::Named(EffortName::new("medium").expect("an effort")),
            fast_mode: true,
        },
    )
}

/// A session with a real writable log, backed by an in-memory session
/// store rather than [`active_session`]'s absent one -- what
/// [`AcpContext::tool_machine`] needs to have anything to build a
/// [`trogonai_harness_tools::result_store::SessionToolResults`] from.
fn writable_native_session(host: &ServerHost) -> crate::active_session::ActiveSessionState {
    let dir = MemoryPrivateDir::with_mode(trogonai_harness_host::Mode::PRIVATE_DIR);
    let store = PrivateStore::new(dir);
    let sessions_root = std::path::Path::new("/home/ada");
    let root = SessionsRoot::over(store, sessions_root, OpenMode::Writable);
    let mut writable = block_on(root.start_writable_session(initial_state(), &host.log_options, &host.session_host()))
        .expect("a fresh session starts writable");
    // `SessionsRoot::start_writable_session` is the low-level start that
    // `trogonai_harness_session::start::start_writable_session` builds on; the child
    // capability install lives in that higher layer's
    // `attach_writable_child_capability`, which is `pub(crate)` to
    // trogonai-harness-session and so not reachable from here. Do by hand what it does,
    // so this fixture carries the same capability a production session
    // start would install.
    let display_path = trogonai_harness_session::layout::session_dir(sessions_root, writable.log().session_id());
    let capability = block_on(trogonai_harness_session::child_store::SessionChildCapability::init(
        writable.log().store().handle().clone(),
        display_path.to_string_lossy(),
        trogonai_harness_session::child_store::Mode::Writable,
    ))
    .expect("a fresh session's directory accepts a child capability");
    writable.install_child_capability(capability);
    crate::active_session::ActiveSessionState::detached(
        SessionId::new("s1").expect("a session id"),
        SessionLog::writable(trogonai_harness_session::NativeWritableSession::EventLog(writable)),
        active_session().settings().clone(),
        trogonai_harness_session::runtime::SessionRuntime::new(8),
        Rc::new(mcp_session_seams()),
        Rc::new(NoCommitter),
    )
}

#[test]
fn a_native_turns_directory_reaches_its_tool_machine() {
    let mut turn = turn();
    let clock = FixedClock::new();
    assert!(turn.tool_machine(&call()).machine(&clock).directory.is_none());

    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the turn holds its directory as an Arc, as with_active_tools does"
    )]
    let directory = Arc::new(crate::prompt::mcp_catalog::SessionMcpDirectory::new(Arc::new(
        crate::prompt::mcp_catalog::SessionMcpCatalog::new(
            turn.handles().clone(),
            CapturedTurnPolicy::captured_from(&dispatched()),
        ),
    )));
    turn.native_mcp_directory = Some(directory);
    assert!(turn.tool_machine(&call()).machine(&clock).directory.is_some());
}

#[test]
fn the_context_carries_the_calls_own_id_and_the_sessions_own_settings() {
    let turn = turn();
    let parts = turn.tool_machine(&call());
    let clock = FixedClock::new();
    let machine = parts.machine(&clock);

    assert_eq!(turn.session_id(), &machine.context.session_id);
    assert_eq!(ToolCallId::new("q-call").expect("a call id"), machine.context.call_id);
    // `dispatched()` captures `PermissionMode::Ask`, distinct from the
    // session's own default of `PermissionMode::Auto` (see
    // `crate::fixture::active_session`), so this also pins that `mode`
    // comes from the turn's captured policy rather than the settings.
    assert_eq!(PermissionMode::Ask, machine.context.mode);
    assert_eq!(Some(std::env::temp_dir().as_path()), machine.context.primary_root());
}

#[test]
fn a_set_mode_arriving_mid_turn_does_not_move_the_call_already_running() {
    let turn = turn();
    turn.handles().session.settings_mut().permission_mode = PermissionMode::Auto;

    let parts = turn.tool_machine(&call());
    let clock = FixedClock::new();
    let machine = parts.machine(&clock);

    assert_eq!(
        PermissionMode::Ask,
        machine.context.mode,
        "the turn was dispatched under Ask; a session/set_mode changing the \
             session to Auto must not change the call already running"
    );
}

#[test]
fn a_freshly_assembled_machine_carries_no_dynamic_tools_or_mutations_but_always_a_journal() {
    let turn = turn();
    let parts = turn.tool_machine(&call());
    let clock = FixedClock::new();
    let machine = parts.machine(&clock);

    assert!(machine.dynamic_tools.is_none());
    assert!(machine.mutations.is_none());
    assert!(
        machine.journal.is_some(),
        "every ACP tool call feeds the session diagnostics ring; dynamic tool and mutation details start absent"
    );
}

struct SilentCaller;

#[async_trait::async_trait(?Send)]
impl trogonai_harness_mcp::runtime::DynamicToolCaller for SilentCaller {
    async fn call(
        &self,
        _name: &str,
        _arguments_json: &str,
    ) -> Result<Option<trogonai_harness_mcp::call_result::CallResult>, trogonai_harness_mcp::runtime::RuntimeError>
    {
        Ok(None)
    }
}

#[test]
fn a_machine_given_a_dynamic_caller_carries_it() {
    let turn = turn();
    let parts = turn
        .tool_machine(&call())
        .with_dynamic_tools(std::sync::Arc::new(SilentCaller));
    let clock = FixedClock::new();
    let machine = parts.machine(&clock);

    assert!(machine.dynamic_tools.is_some());
}

/// A turn with no writable session open must not claim a tool-result
/// store, and a turn with one open must actually be able to read back
/// through it: the two facts a hardcoded `None` and a silently-always-
/// `None` method are each separately indistinguishable from, until
/// something reads through them. This is the ACP entry point's own
/// version of `NativeAppRuntimeComposition`'s
/// `a_stored_tool_result_this_runs_own_session_wrote_reads_back_through_read_tool_result`;
/// nothing here is inherited from that test running, because ACP builds
/// its `ToolContext` through a wholly separate `tool_machine`.
#[test]
fn a_stored_tool_result_this_turns_own_session_wrote_reads_back_through_read_tool_result() {
    // Before any writable session is open, the field's fallback is what
    // production relied on before this row: a hardcoded `None`. A method
    // that stayed `None` on every path would look identical from here.
    let empty_turn = turn();
    assert!(
        empty_turn.tool_machine(&call()).context().tool_result_store.is_none(),
        "a turn with no writable session open must not claim a tool-result store"
    );

    let turn = writable_turn();

    // File a result directly under the session's own tool-results
    // child, the same way a turn whose output was too large for the
    // transcript would.
    let stored_text = "needle-in-a-stored-result ".repeat(64);
    let handle = {
        let mut writable_guard = block_on(turn.handles().session.log.lock());
        let writable = writable_guard.as_mut().expect("the session just started is open");
        let capability = writable
            .child_capability()
            .expect("a freshly started session carries an installed child capability");
        block_on(trogonai_harness_tools::result_store::store_large_result(
            capability,
            "q-call",
            "grep_files",
            &stored_text,
        ))
        .expect("the in-memory session store accepts the write")
    };

    // The production path: this is the same call `tool_machine` makes
    // to build a `ToolContext` for every real tool call on this entry
    // point.
    let parts = turn.tool_machine(&call());
    assert!(
        parts.context().tool_result_store.is_some(),
        "a turn with an open, capability-bearing session returns a store"
    );

    let outcome = block_on(
        trogonai_harness_tools::ReadToolResultTool::default()
            .call(serde_json::json!({ "handle": handle.as_str() }), parts.context()),
    )
    .expect("the stored result is read back, not refused as absent");

    assert!(
        outcome.content.contains("needle-in-a-stored-result"),
        "the window read back should contain what was actually stored: {}",
        outcome.content
    );
}
