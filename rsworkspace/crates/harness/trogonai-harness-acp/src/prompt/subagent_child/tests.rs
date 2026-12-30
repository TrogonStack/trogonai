use std::rc::Rc;

use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, Runtime};
use trogonai_harness_agent::subagent_execution::turn_context::SessionWrite;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{Entropy, Mode as FileMode, Timer};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::{attach_loaded_writable_child_capability, start_writable_session};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot as SessionWorkspaceRoot};
use trogonai_harness_subagent::authority::{HostAuthority, HostResolveError, HostResolver};
use trogonai_harness_subagent::{AdmissionInput, OperationId};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModeId, ModelId, Profile, SessionId};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::RequestId;
use crate::prompt::context::CapturedTurnPolicy;
use crate::prompt_seam::PromptRequest;

use super::*;
use trogonai_harness_agent::tool_contracts::ToolExecutionRequest;
use trogonai_harness_permissions::SessionGrants;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_types::ToolStatus;

const ROOT: &str = "root-session";
const CHILD: &str = "child-session";
const PROJECT: &str = "/projects/trogonai";

/// Entropy that is the same every time, so an id a test reads back is the
/// id the test can be written against.
struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, bytes: &mut [u8]) {
        bytes.fill(7);
    }
}

/// A resolver that refuses every root, for a test where host authority is
/// not what is measured.
struct NoHostAuthority;

impl HostResolver for NoHostAuthority {
    fn resolve(&self, _root_id: &SessionId) -> Result<HostAuthority, HostResolveError> {
        Err(HostResolveError::Unavailable)
    }
}

/// The preferences a session started under this test opens with.
#[derive(Debug)]
struct Settings;

#[async_trait]
impl MigrationSettings for Settings {
    async fn for_workspace(&self, _workspace_root: &SessionWorkspaceRoot) -> DurableSessionPreferences {
        DurableSessionPreferences {
            provider: None,
            service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
            model: ModelId::new("session/default").expect("a model name"),
            effort: ReasoningEffort::Auto,
            fast_mode: false,
        }
    }
}

/// A store with `ROOT` started and dropped, and `CHILD` started and held
/// open, both under the same clock, timer and cancel token `host` was
/// built over.
///
/// A self-contained stand-in for `trogonai_harness_agent`'s own tool-host-runtime test
/// harness: that module's is `#[cfg(test)]`, which never crosses a crate
/// boundary, so [`ChildRunner::run`]'s own coverage builds its
/// [`SessionStore`]/[`WritableSession`] preamble here instead.
fn store_and_opened_child(
    clock: &Arc<dyn Clock>,
    timer: &Arc<dyn Timer>,
    cancel: &CancelToken,
    host: &SessionHost<'_>,
) -> (SessionStore, LoadedWritableSession) {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let root = futures_executor::block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable))
        .expect("a root under a fresh home");
    let store = SessionStore::new(
        root,
        SessionWorkspaceRoot::new(PROJECT).expect("an absolute root"),
        Arc::new(Settings),
    );
    let wait = |cancel: &CancelToken| HeldCommitWait {
        within: std::time::Duration::from_millis(2000),
        clock: Arc::clone(clock),
        timer: Arc::clone(timer),
        cancel: cancel.clone(),
    };
    let preferences = || DurableSessionPreferences {
        provider: None,
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
        model: ModelId::new("session/default").expect("a model name"),
        effort: ReasoningEffort::Auto,
        fast_mode: false,
    };
    let started_root = futures_executor::block_on(start_writable_session(
        &store,
        DurableSessionState::new(
            SessionId::new(ROOT).expect("a session id"),
            SessionWorkspaceRoot::new(PROJECT).expect("an absolute root"),
            UnixMillis::new(1),
            preferences(),
        ),
        &SessionLogOptions::default(),
        wait(cancel),
        host,
    ))
    .expect("a fresh root session");
    drop(started_root);

    let mut opened = futures_executor::block_on(store.root().start_conversation_session(
        DurableSessionState::new(
            SessionId::new(CHILD).expect("a session id"),
            SessionWorkspaceRoot::new(PROJECT).expect("an absolute root"),
            UnixMillis::new(1),
            preferences(),
        ),
        &SessionLogOptions::default(),
        host,
    ))
    .expect("a fresh child session");
    futures_executor::block_on(attach_loaded_writable_child_capability(
        store.root().display_root(),
        &mut opened,
    ))
    .expect("a child hold beside the session");

    (store, opened)
}

fn turn_ctx() -> AcpContext<OfflineTransport> {
    turn_ctx_tapped(Collected::default(), false)
}

fn turn_ctx_tapped(tap: Collected, hooks: bool) -> AcpContext<OfflineTransport> {
    let mut state = server_state_writing(tap);
    if hooks {
        state.hooks.stage(
            crate::hooks::HookOptions::from_params(Some(&serde_json::json!({"_meta": {"trogonai": {"hooks": {}}}})))
                .expect("well formed options"),
        );
        state.hooks.commit();
        state.connection.borrow_mut().workspace_root = Some(WorkspaceRoot::new(PROJECT).expect("valid workspace root"));
    }
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let dispatched = PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    };
    AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched))
}

struct ApprovalProbe(trogonai_harness_contracts::ToolSpec);

#[async_trait(?Send)]
impl trogonai_harness_contracts::Tool for ApprovalProbe {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        &self.0
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn call(
        &self,
        _: serde_json::Value,
        context: &trogonai_harness_contracts::ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        assert_eq!(context.call_id.as_str(), "approved-child-call");
        Ok(trogonai_harness_contracts::ToolOutcome::text("approved"))
    }
}

#[test]
fn child_dispatch_carries_exact_admission_without_retaining_or_widening_it() {
    futures_executor::block_on(async {
        let mut ctx = turn_ctx();
        let call = ToolCall::local(
            ToolCallId::new("approved-child-call").unwrap(),
            ToolName::new("approval_probe").unwrap(),
            "{}".into(),
        );
        ctx.active_registry = Some(
            trogonai_harness_tooling::Registry::new()
                .with(Arc::new(ApprovalProbe(trogonai_harness_contracts::ToolSpec {
                    name: call.name.clone(),
                    description: String::new(),
                    input_schema: serde_json::json!({}),
                    permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
                    risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
                    permission_category: None,
                })))
                .unwrap(),
        );
        let raw = ctx.tool_machine(&call);
        assert_eq!(
            raw.dispatcher().dispatch(&call, raw.context()).await.status,
            ToolStatus::Denied
        );
        let grants = SessionGrants::new();
        let request = ToolExecutionRequest::new(call.clone(), ToolExecutionAuthority::Ordinary, &grants, &[], 4096);
        let admitted = ChildDispatchFactory::for_call(&ctx, &request);
        assert_eq!(
            admitted.dispatcher().dispatch(&call, admitted.context()).await.status,
            ToolStatus::Success
        );

        let mut changed = call.clone();
        changed.arguments_json = "{\"changed\":true}".into();
        assert_eq!(
            admitted
                .dispatcher()
                .dispatch(&changed, admitted.context())
                .await
                .status,
            ToolStatus::Denied
        );
        assert!(ctx.handles().session.settings().session_grants.grants().is_empty());
        assert_eq!(
            raw.dispatcher().dispatch(&call, raw.context()).await.status,
            ToolStatus::Denied
        );
        ctx.handles().session.cancel_token.cancel();
        assert_eq!(
            admitted.dispatcher().dispatch(&call, admitted.context()).await.status,
            ToolStatus::Cancelled
        );
    });
}

#[test]
fn a_runner_that_was_never_bound_cannot_reach_a_parent() {
    // `Runtime` is a per-call view stitched from a live `SessionStore`, `SessionHost` and
    // `HostResolver`; standing one up is exactly the preamble `trogonai_harness_agent`'s
    // own tool-host tests keep in a dedicated harness.
    let ctx = turn_ctx();
    let runner = SubagentChild::new(&ctx);
    assert!(!runner.is_bound());
}

#[test]
fn a_bound_runner_whose_gateway_is_offline_fails_the_turn_without_panicking() {
    let outcome = run_offline_child(&turn_ctx());
    assert_eq!(outcome, Err(ServiceError::ProviderFailed));
}

#[test]
fn a_child_runtime_reports_its_model_calls_under_its_work() {
    let tap = Collected::default();
    let _ = run_offline_child(&turn_ctx_tapped(tap.clone(), true));

    let events: Vec<serde_json::Value> = tap
        .frames()
        .iter()
        .map(|frame| serde_json::from_str::<serde_json::Value>(frame).expect("a frame"))
        .filter(|frame| frame["method"] == crate::wire::HOOK_METHOD)
        .map(|frame| frame["params"].clone())
        .collect();
    let child: Vec<_> = events.iter().filter(|event| event["workId"] == "r-work").collect();
    let starts = child.iter().filter(|e| e["type"] == "model.start").count();
    let ends: Vec<_> = child.iter().filter(|e| e["type"] == "model.end").collect();
    assert!(starts >= 1, "{events:?}");
    assert_eq!(ends.len(), starts, "{events:?}");
    assert!(ends.iter().all(|end| end["outcome"] == "failed"));
    assert_eq!(child[0]["modelId"], 1);
}

fn run_offline_child(ctx: &AcpContext<OfflineTransport>) -> Result<RunOutcome, ServiceError> {
    // [`trogonai_harness_host::memory::OfflineTransport`] fails every request it is given,
    // so the outcome that comes back is proof the assembly above it ran to completion
    // rather than a canned answer standing in for it.
    ctx.handles().connection.borrow_mut().workspace_root =
        Some(WorkspaceRoot::new(PROJECT).expect("valid workspace root"));

    let base_clock = FixedClock::new();
    let timer: Arc<dyn Timer> = Arc::new(FixedTimer::on(base_clock.clone()));
    let clock: Arc<dyn Clock> = Arc::new(base_clock);
    let entropy = NoEntropy;
    let cancel = CancelToken::new();
    let tracer = Arc::new(Tracer::disabled());
    let host = SessionHost {
        clock: &clock,
        timer: timer.as_ref(),
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let (sessions, mut opened) = store_and_opened_child(&clock, &timer, &cancel, &host);
    let start = ChildSessionStart {
        options: SessionLogOptions::default(),
        wait: HeldCommitWait {
            within: std::time::Duration::from_millis(2000),
            clock: Arc::clone(&clock),
            timer: Arc::clone(&timer),
            cancel: cancel.clone(),
        },
    };

    let runtime = Runtime::new(
        &sessions,
        &host,
        SessionId::new(ROOT).expect("a session id"),
        &NoHostAuthority,
        &start,
    );
    let runner = SubagentChild::new(ctx);
    runner.bind(&runtime);

    let options = SessionLogOptions::default();
    let write = SessionWrite {
        options: &options,
        host: &host,
    };
    let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
        .expect("a turn over a fresh session")
        .running_work(trogonai_harness_types::WorkId::new("r-work").expect("a work id"));
    let mut communication = None;

    let admission = AdmissionSnapshot::captured(AdmissionInput::new(ROOT, CHILD, "anthropic/claude-opus-5"))
        .expect("a parent, a source and a model is enough");

    let message = QueuedMessage::new(
        OperationId::new("r-work").expect("an operation name"),
        SessionId::new(ROOT).expect("a session id"),
        "do the thing",
        UnixMillis::new(1),
    );

    futures_executor::block_on(runner.run(&mut turn, message, admission, &CancelToken::new(), &mut communication))
}

const CHILD_DONE_TURN: &str = concat!(
    "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    "data: [DONE]\n\n",
);

struct AppendNote;

#[async_trait(?Send)]
impl trogonai_harness_host::model_call_plugin::ModelCallConnector for AppendNote {
    async fn before_call(
        &self,
        input: trogonai_harness_host::model_call_plugin::BeforeCall,
    ) -> Result<
        trogonai_harness_host::model_call_plugin::CallDecision,
        trogonai_harness_host::model_call_plugin::ModelCallPluginError,
    > {
        input.check()?;
        Ok(trogonai_harness_host::model_call_plugin::CallDecision::Append(
            "plugin note".to_owned(),
        ))
    }

    async fn after_call(
        &self,
        _input: trogonai_harness_host::model_call_plugin::AfterCall,
    ) -> Result<Option<String>, trogonai_harness_host::model_call_plugin::ModelCallPluginError> {
        Ok(None)
    }
}

struct AbortSessionHook;

#[async_trait(?Send)]
impl trogonai_harness_agent::model_call_hook::ModelCallHook for AbortSessionHook {
    async fn before_call(
        &self,
        _call: trogonai_harness_agent::model_call_hook::ModelCallIndex,
        _assembled: &[trogonai_harness_types::Message],
    ) -> trogonai_harness_agent::model_call_hook::CallMessages {
        trogonai_harness_agent::model_call_hook::CallMessages::Abort
    }
}

fn request_bodies(script: &trogonai_harness_host::memory::ScriptedTransport) -> Vec<String> {
    script
        .sent()
        .into_iter()
        .filter_map(|request| request.body.map(|body| String::from_utf8_lossy(&body).into_owned()))
        .collect()
}

fn run_scripted_child(plugin: bool, session_abort: bool) -> (Result<RunOutcome, ServiceError>, Vec<String>) {
    let script = Arc::new(
        trogonai_harness_host::memory::ScriptedTransport::new()
            .answering(trogonai_harness_host::memory::ScriptedReply::new(200).body(CHILD_DONE_TURN.as_bytes())),
    );
    let mut handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store_over(
        Arc::clone(&script),
        Collected::default(),
    );
    handles.workspace_root = Some(WorkspaceRoot::new(PROJECT).expect("valid workspace root"));
    handles.connection.borrow_mut().workspace_root = Some(WorkspaceRoot::new(PROJECT).expect("valid workspace root"));
    if plugin {
        let hook = trogonai_harness_agent::model_call_plugin::ModelCallPlugin::new(Arc::new(AppendNote)).hook(None);
        Rc::get_mut(&mut handles.cfg)
            .expect("the launch config is unique")
            .model_call_hook = Some(hook);
    }
    if session_abort {
        *handles.session.model_call_hook.borrow_mut() = Some(Arc::new(AbortSessionHook));
    }
    let ctx = crate::prompt::subagent_test_support::turn_ctx(handles);

    let base_clock = FixedClock::new();
    let timer: Arc<dyn Timer> = Arc::new(FixedTimer::on(base_clock.clone()));
    let clock: Arc<dyn Clock> = Arc::new(base_clock);
    let entropy = NoEntropy;
    let cancel = CancelToken::new();
    let tracer = Arc::new(Tracer::disabled());
    let host = SessionHost {
        clock: &clock,
        timer: timer.as_ref(),
        entropy: &entropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let (sessions, mut opened) = store_and_opened_child(&clock, &timer, &cancel, &host);
    let start = ChildSessionStart {
        options: SessionLogOptions::default(),
        wait: HeldCommitWait {
            within: std::time::Duration::from_millis(2000),
            clock: Arc::clone(&clock),
            timer: Arc::clone(&timer),
            cancel: cancel.clone(),
        },
    };
    let runtime = Runtime::new(
        &sessions,
        &host,
        SessionId::new(ROOT).expect("a session id"),
        &NoHostAuthority,
        &start,
    );
    let runner = SubagentChild::new(&ctx);
    runner.bind(&runtime);
    let options = SessionLogOptions::default();
    let write = SessionWrite {
        options: &options,
        host: &host,
    };
    let mut turn = TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled()))
        .expect("a turn over a fresh session")
        .running_work(trogonai_harness_types::WorkId::new("r-work").expect("a work id"));
    let admission = AdmissionSnapshot::captured(AdmissionInput::new(ROOT, CHILD, "anthropic/claude-opus-5"))
        .expect("a parent, a source and a model is enough");
    let message = QueuedMessage::new(
        OperationId::new("r-work").expect("an operation name"),
        SessionId::new(ROOT).expect("a session id"),
        "do the thing",
        UnixMillis::new(1),
    );
    let outcome = futures_executor::block_on(runner.run(&mut turn, message, admission, &CancelToken::new(), &mut None));
    (outcome, request_bodies(&script))
}

#[test]
fn a_native_acp_child_without_a_plugin_sends_no_plugin_note() {
    let (outcome, bodies) = run_scripted_child(false, false);
    assert_eq!(outcome, Ok(RunOutcome::Completed), "{bodies:?}");
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(!bodies[0].contains("[model-call-plugin]"), "{}", bodies[0]);
}

#[test]
fn a_native_acp_child_runs_the_launch_plugin_and_not_the_session_hook() {
    let (outcome, bodies) = run_scripted_child(true, true);
    assert_eq!(outcome, Ok(RunOutcome::Completed), "{bodies:?}");
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert!(bodies[0].contains("[model-call-plugin] plugin note"), "{}", bodies[0]);
    assert!(bodies[0].contains("do the thing"), "{}", bodies[0]);
    assert!(!bodies[0].contains("rust-fixture-key"), "{}", bodies[0]);
}
