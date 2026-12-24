//! Shared session-store fixtures for ACP subagent prompt tests.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Clock, Entropy, HttpTransport, Mode as FileMode, Timer};
use trogonai_harness_session::durable_state::DurableSessionState;
use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::log::Options as SessionLogOptions;
use trogonai_harness_session::log_markers::OpenMode;
use trogonai_harness_session::migration::MigrationSettings;
use trogonai_harness_session::root::SessionsRoot;
use trogonai_harness_session::start::start_writable_session;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::{DurableSessionPreferences, WorkspaceRoot as SessionWorkspaceRoot};
use trogonai_harness_subagent::command::{
    Command, ConfigureCommand, ConfigureInput, InspectCommand, InspectInput, InspectSection, LifecycleCommand,
    LifecycleInput, MessageCommand, MessageInput, MessageMilestoneInput, MessageSendInput, RelationshipAction,
    RelationshipCommand, RelationshipInput,
};
use trogonai_harness_subagent::lifecycle::LifecycleAction;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModeId, ModelId, Profile, SessionId, ToolCall, ToolCallId, ToolName, UnixMillis};

use crate::fixture::{Collected, active_session, server_state_over};
use crate::jsonrpc::RequestId;
use crate::prompt::context::{AcpContext, CapturedTurnPolicy};
use crate::prompt::handle_prompt::SharedTurn;
use crate::prompt::subagent_host::{SubagentHostBundle, try_install_subagent_host};
use crate::prompt::subagent_provider::AcpSubagentProvider;
use crate::prompt::subagent_registry::register_subagent_tool;
use crate::prompt_seam::PromptRequest;

mod constants;
pub use constants::{CHILD, MISSING_CHILD, PROJECT, ROOT};

struct NoEntropy;

impl Entropy for NoEntropy {
    fn fill(&self, _buf: &mut [u8]) {}
}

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

/// An opened session store with one writable root session for subagent tests.
pub fn test_subagent_session_store(clock: &Arc<dyn Clock>, timer: &Arc<dyn Timer>) -> SessionStore {
    let home = MemoryPrivateDir::with_mode(FileMode::PRIVATE_DIR);
    home.put_dir(Profile::DIR_NAME, FileMode::PRIVATE_DIR)
        .put_dir(Profile::SESSIONS_DIR, FileMode::PRIVATE_DIR);
    let root =
        block_on(SessionsRoot::from_home(home.as_ref(), "/home/ada", OpenMode::Writable)).expect("a sessions root");
    let store = SessionStore::new(
        root,
        SessionWorkspaceRoot::new(PROJECT).expect("an absolute workspace root"),
        Arc::new(Settings),
    );
    let cancel = trogonai_harness_host::CancelToken::new();
    let tracer = Arc::new(trogonai_harness_host::trace::Tracer::disabled());
    let host = SessionHost {
        clock,
        timer: timer.as_ref(),
        entropy: &NoEntropy,
        cancel: &cancel,
        tracer: &tracer,
    };
    let wait = HeldCommitWait {
        within: std::time::Duration::from_millis(2_000),
        clock: Arc::clone(clock),
        timer: Arc::clone(timer),
        cancel: cancel.clone(),
    };
    let started = block_on(start_writable_session(
        &store,
        DurableSessionState::new(
            SessionId::new(ROOT).expect("a session id"),
            SessionWorkspaceRoot::new(PROJECT).expect("an absolute workspace root"),
            UnixMillis::new(1),
            DurableSessionPreferences {
                provider: None,
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("session/default").expect("a model name"),
                effort: ReasoningEffort::Auto,
                fast_mode: false,
            },
        ),
        &SessionLogOptions::default(),
        wait,
        &host,
    ))
    .expect("a started root session");
    drop(started);

    store
}

/// Prompt handles with a child session store installed on the connection.
pub fn prompt_handles_with_subagent_store() -> crate::prompt_seam::PromptHandles<OfflineTransport> {
    prompt_handles_with_subagent_store_over(OfflineTransport, Collected::default())
}

/// [`prompt_handles_with_subagent_store`], with the gateway talking to
/// `transport` and frames written to `sink`.
pub fn prompt_handles_with_subagent_store_over<Transport>(
    transport: Transport,
    sink: impl crate::jsonrpc::FrameSink + 'static,
) -> crate::prompt_seam::PromptHandles<Transport> {
    let mut state = server_state_over(transport, sink);
    let mut session = active_session();
    session.session_id = SessionId::new(ROOT).expect("a session id");
    state.active_session = Some(session);
    let clock: Arc<dyn Clock> = Arc::new(FixedClock::new());
    let timer: Arc<dyn Timer> = Arc::new(FixedTimer::on(FixedClock::new()));
    state.connection.borrow_mut().subagent_store = Some(test_subagent_session_store(&clock, &timer));
    state.prompt_handles().expect("a session to run in")
}

/// One turn context built from handles that already carry a child store.
pub fn turn_ctx<Transport>(handles: crate::prompt_seam::PromptHandles<Transport>) -> AcpContext<Transport> {
    AcpContext::new(
        handles,
        CapturedTurnPolicy::captured_from(&PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(1)),
            params: None,
            mode: ModeId::new("inspect").expect("valid mode id"),
            permission_mode: PermissionMode::Ask,
        }),
    )
}

/// A provider, host bundle, and turn wired the way `handle_prompt` does.
#[allow(clippy::type_complexity)]
pub fn bound_provider_state() -> (
    Rc<RefCell<AcpContext<OfflineTransport>>>,
    Option<Rc<SubagentHostBundle<OfflineTransport>>>,
    Arc<AcpSubagentProvider>,
) {
    let handles = prompt_handles_with_subagent_store();
    let provider = Arc::clone(&handles.subagent_provider);
    let host = try_install_subagent_host(&handles);
    let turn = Rc::new(RefCell::new(turn_ctx(handles)));
    if let Some(bundle) = &host {
        provider.bind_turn(&turn, bundle);
    }
    (turn, host, provider)
}

/// A sample managed subagent tool call.
pub fn subagent_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        r#"{"action":"run","task":"review the diff"}"#.into(),
    )
}

/// JSON arguments for a one-off create subagent tool call.
pub fn create_tool_arguments(task: &str) -> String {
    format!(r#"{{"command":{{"create":{{"name":"reviewer","mode":"one_off","prompt":"{task}"}}}}}}"#)
}

/// A subagent tool call carrying a create command.
pub fn create_tool_call(task: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        create_tool_arguments(task),
    )
}

/// JSON arguments for a lifecycle cancel command.
pub fn lifecycle_tool_arguments(child_id: &str) -> String {
    format!(r#"{{"command":{{"lifecycle":{{"id":"{child_id}","action":"cancel"}}}}}}"#)
}

/// A subagent tool call in the model-facing `request` form, messaging one agent.
pub fn request_message_tool_call(agent: &str, message: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        serde_json::json!({
            "request": { "action": "message", "agent": agent, "message": message }
        })
        .to_string(),
    )
}

/// JSON arguments for a message send command.
pub fn message_tool_arguments(child_id: &str, content: &str) -> String {
    format!(r#"{{"command":{{"message":{{"send":{{"id":"{child_id}","content":"{content}"}}}}}}}}"#)
}

/// A subagent tool call carrying a message send command.
pub fn message_tool_call(child_id: &str, content: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        message_tool_arguments(child_id, content),
    )
}

/// JSON arguments for a configure command.
pub fn configure_tool_arguments(child_id: &str) -> String {
    format!(r#"{{"command":{{"configure":{{"id":"{child_id}","model":"openai/gpt-5"}}}}}}"#)
}

/// A subagent tool call carrying a configure command.
pub fn configure_tool_call(child_id: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        configure_tool_arguments(child_id),
    )
}

/// JSON arguments for a lifecycle resume command.
pub fn lifecycle_resume_tool_arguments(child_id: &str) -> String {
    format!(r#"{{"command":{{"lifecycle":{{"id":"{child_id}","action":"resume"}}}}}}"#)
}

/// A subagent tool call carrying a lifecycle resume command.
pub fn lifecycle_resume_tool_call(child_id: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        lifecycle_resume_tool_arguments(child_id),
    )
}

/// A subagent tool call carrying a lifecycle cancel command.
pub fn lifecycle_tool_call(child_id: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        lifecycle_tool_arguments(child_id),
    )
}

/// JSON arguments for a lifecycle close command.
pub fn lifecycle_close_tool_arguments(child_id: &str) -> String {
    format!(r#"{{"command":{{"lifecycle":{{"id":"{child_id}","action":"close"}}}}}}"#)
}

/// A subagent tool call carrying a lifecycle close command.
pub fn lifecycle_close_tool_call(child_id: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        lifecycle_close_tool_arguments(child_id),
    )
}

/// JSON arguments for a lifecycle reopen command.
pub fn lifecycle_reopen_tool_arguments(child_id: &str) -> String {
    format!(r#"{{"command":{{"lifecycle":{{"id":"{child_id}","action":"reopen"}}}}}}"#)
}

/// A subagent tool call carrying a lifecycle reopen command.
pub fn lifecycle_reopen_tool_call(child_id: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        lifecycle_reopen_tool_arguments(child_id),
    )
}

/// JSON arguments for a relationship detach command.
pub fn relationship_detach_tool_arguments(child_id: &str) -> String {
    format!(r#"{{"command":{{"relationship":{{"action":"detach","id":"{child_id}"}}}}}}"#)
}

/// A subagent tool call carrying a relationship detach command.
pub fn relationship_detach_tool_call(child_id: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        relationship_detach_tool_arguments(child_id),
    )
}

/// JSON arguments for a milestone message command.
pub fn milestone_tool_arguments(name: &str) -> String {
    format!(r#"{{"command":{{"message":{{"milestone":{{"name":"{name}"}}}}}}}}"#)
}

/// A subagent tool call carrying a milestone message command.
pub fn milestone_tool_call(name: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        milestone_tool_arguments(name),
    )
}

/// JSON arguments for a persistent create command.
pub fn persistent_create_tool_arguments(task: &str) -> String {
    format!(r#"{{"command":{{"create":{{"name":"reviewer","mode":"persistent","prompt":"{task}"}}}}}}"#)
}

/// A subagent tool call carrying a persistent create command.
pub fn persistent_create_tool_call(task: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        persistent_create_tool_arguments(task),
    )
}

/// JSON arguments for an inspect command with explicit sections.
pub fn inspect_tool_arguments_with_sections(child_id: &str, sections: &[&str]) -> String {
    let joined = sections
        .iter()
        .map(|section| format!("\"{section}\""))
        .collect::<Vec<_>>()
        .join(",");
    format!(r#"{{"command":{{"inspect":{{"id":"{child_id}","sections":[{joined}]}}}}}}"#)
}

/// A subagent tool call carrying an inspect command with explicit sections.
pub fn inspect_tool_call_with_sections(child_id: &str, sections: &[&str], call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        inspect_tool_arguments_with_sections(child_id, sections),
    )
}

/// Prompt handles with the subagent tool registered on the launch registry.
pub fn prompt_handles_with_subagent_tool() -> crate::prompt_seam::PromptHandles<OfflineTransport> {
    prompt_handles_with_subagent_tool_over(OfflineTransport, Collected::default())
}

/// [`prompt_handles_with_subagent_tool`], with the gateway talking to
/// `transport` and frames written to `sink`.
pub fn prompt_handles_with_subagent_tool_over<Transport>(
    transport: Transport,
    sink: impl crate::jsonrpc::FrameSink + 'static,
) -> crate::prompt_seam::PromptHandles<Transport> {
    let mut handles = prompt_handles_with_subagent_store_over(transport, sink);
    if let Some(cfg) = Rc::get_mut(&mut handles.cfg) {
        let provider: Arc<dyn trogonai_harness_subagent::SubagentProvider> = handles.subagent_provider.clone();
        register_subagent_tool(&mut cfg.tool_registry, provider, false).expect("a fresh registry has no subagent tool");
    }
    handles
}

/// A turn, host bundle, provider, and shared executor wired like `handle_prompt`.
#[allow(clippy::type_complexity)]
pub fn bound_shared_turn_state() -> (
    Rc<RefCell<AcpContext<OfflineTransport>>>,
    SharedTurn<OfflineTransport>,
    Option<Rc<SubagentHostBundle<OfflineTransport>>>,
    Arc<AcpSubagentProvider>,
) {
    bound_shared_turn_state_over(prompt_handles_with_subagent_tool())
}

/// [`bound_shared_turn_state`], over handles the caller built.
#[allow(clippy::type_complexity)]
pub fn bound_shared_turn_state_over<Transport: HttpTransport + Clone + 'static>(
    handles: crate::prompt_seam::PromptHandles<Transport>,
) -> (
    Rc<RefCell<AcpContext<Transport>>>,
    SharedTurn<Transport>,
    Option<Rc<SubagentHostBundle<Transport>>>,
    Arc<AcpSubagentProvider>,
) {
    let provider = Arc::clone(&handles.subagent_provider);
    let host = try_install_subagent_host(&handles);
    let turn = Rc::new(RefCell::new(turn_ctx(handles)));
    if let Some(bundle) = &host {
        provider.bind_turn(&turn, bundle);
    }
    let shared = SharedTurn::new(Rc::clone(&turn));
    (turn, shared, host, provider)
}

/// JSON arguments for an inspect subagent tool call.
pub fn inspect_tool_arguments(child_id: &str) -> String {
    format!(r#"{{"command":{{"inspect":{{"id":"{child_id}","sections":["status"]}}}}}}"#)
}

/// A subagent tool call carrying an inspect command.
pub fn inspect_tool_call(child_id: &str, call_id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        inspect_tool_arguments(child_id),
    )
}

/// A message send command aimed at one child session id.
pub fn message_send_command(child_id: &str, content: &str) -> Command {
    Command::Message(
        MessageCommand::validated(MessageInput {
            send: Some(MessageSendInput {
                id: child_id.to_owned(),
                content: content.to_owned(),
            }),
            ..MessageInput::default()
        })
        .expect("a valid message command"),
    )
}

/// A configure command aimed at one child session id.
pub fn configure_command(child_id: &str) -> Command {
    Command::Configure(
        ConfigureCommand::validated(ConfigureInput {
            id: child_id.to_owned(),
            name: None,
            model: Some("openai/gpt-5".into()),
            effort: None,
            permission_mode: None,
            notifications: None,
        })
        .expect("a valid configure command"),
    )
}

/// A lifecycle resume command aimed at one child session id.
pub fn lifecycle_resume_command(child_id: &str) -> Command {
    Command::Lifecycle(
        LifecycleCommand::validated(LifecycleInput {
            id: child_id.to_owned(),
            action: LifecycleAction::Resume,
        })
        .expect("a valid lifecycle command"),
    )
}

/// A lifecycle close command aimed at one child session id.
pub fn lifecycle_close_command(child_id: &str) -> Command {
    Command::Lifecycle(
        LifecycleCommand::validated(LifecycleInput {
            id: child_id.to_owned(),
            action: LifecycleAction::Close,
        })
        .expect("a valid lifecycle command"),
    )
}

/// A lifecycle reopen command aimed at one child session id.
pub fn lifecycle_reopen_command(child_id: &str) -> Command {
    Command::Lifecycle(
        LifecycleCommand::validated(LifecycleInput {
            id: child_id.to_owned(),
            action: LifecycleAction::Reopen,
        })
        .expect("a valid lifecycle command"),
    )
}

/// A relationship detach command aimed at one child session id.
pub fn relationship_detach_command(child_id: &str) -> Command {
    Command::Relationship(
        RelationshipCommand::validated(RelationshipInput {
            action: RelationshipAction::Detach,
            id: child_id.to_owned(),
            parent_id: None,
        })
        .expect("a valid relationship command"),
    )
}

/// A milestone message command.
pub fn milestone_command(name: &str) -> Command {
    Command::Message(
        MessageCommand::validated(MessageInput {
            send: None,
            milestone: Some(MessageMilestoneInput { name: name.to_owned() }),
        })
        .expect("a valid milestone command"),
    )
}

/// An inspect command aimed at one child session id.
pub fn inspect_command(child_id: &str) -> Command {
    Command::Inspect(
        InspectCommand::validated(InspectInput {
            id: Some(child_id.to_owned()),
            sections: vec![InspectSection::Status],
            ..InspectInput::default()
        })
        .expect("a valid inspect command"),
    )
}

#[cfg(test)]
mod tests;
