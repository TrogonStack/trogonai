//! Where `session/prompt` is handed to whatever runs the turn, until
//! `prompt.rs` lands.
//!
//! `handlePrompt` reads the connection through the `*ServerState` it is
//! handed. A future stored in that state cannot borrow it, so the turn is
//! given [`PromptHandles`] instead: clones of the shared handles the state is
//! made of, which is everything `handlePrompt` reaches through the pointer.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use async_trait::async_trait;
use thiserror::Error;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_config::context_limits::Limits;
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_types::{ModeId, ProviderUsage};
use trogonai_harness_workspace::access::WorkspaceAccess;
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::active_session::ActiveSessionState;
use crate::jsonrpc::{RequestId, RpcError, error_code};
use crate::legacy_url::PendingLegacyUrls;
use crate::outbound::OutboundRequests;
use crate::server::{Connection, ServerHost, SharedWriter};
use crate::wire::StopReason;

/// Why the turn could not be run at all.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PromptError {
    /// Nothing on this host runs a turn.
    #[error("prompt handling is not available")]
    Unsupported,
}

/// One `session/prompt` as the handler receives it: the request itself and
/// what `startPrompt` read off the active session the moment the turn began.
#[derive(Debug)]
pub struct PromptRequest {
    /// The request's id, answered when the turn ends.
    pub id: Option<RequestId>,
    /// The request's `params`, as sent.
    pub params: Option<serde_json::Value>,
    /// The session's mode when the turn began.
    pub mode: ModeId,
    /// The session's permission mode when the turn began.
    pub permission_mode: PermissionMode,
    /// [`Self::params`] as `startPrompt` read them, with the images already
    /// snapshotted, so the turn neither decodes nor captures them again.
    pub input: crate::prompt::input::ParsedPromptInput,
}

/// What a turn reaches of the connection: the `*ServerState` `handlePrompt`
/// is handed, as handles a future can own.
pub struct PromptHandles<Transport> {
    /// Host-owned MCP access for component sessions.
    pub mcp_broker: Option<Arc<dyn crate::mcp_broker::AcpMcpBroker>>,
    /// Optional source observation consumer shared with typed embedders.
    pub observation: Option<Rc<dyn trogonai_harness_output::session_event::SessionObserver>>,
    /// Typed execution hooks, when the host opted in.
    pub hooks: Option<crate::hooks::HookPublisher>,
    /// What the process was launched with.
    pub cfg: Rc<LaunchConfig<Transport>>,
    /// What the connection borrows from the host.
    pub host: Rc<ServerHost>,
    /// Where every frame to the client goes.
    pub writer: SharedWriter,
    /// Requests sent to the client and not yet answered.
    pub outbound: Arc<OutboundRequests>,
    /// Legacy URL interactions the client has not completed.
    pub legacy_urls: Rc<PendingLegacyUrls>,
    /// What `initialize` resolved and the runtimes the connection keeps.
    pub connection: Rc<RefCell<Connection>>,
    /// The workspace `initialize` resolved, once it has.
    pub workspace_root: Option<WorkspaceRoot>,
    /// What the workspace lets the agent reach.
    pub workspace_access: WorkspaceAccess,
    /// How much context the model is given.
    pub context_limits: Limits,
    /// The session the turn runs in.
    pub session: ActiveSessionState,
    /// Executes subagent tool calls for parent turns on this connection.
    pub subagent_provider: Arc<crate::prompt::subagent_provider::AcpSubagentProvider>,
    /// How far the turn's prompt has got, shared with the slot that answers
    /// its request.
    pub lifecycle: crate::prompt_lifecycle::PromptLifecycle,
}

impl<Transport> Clone for PromptHandles<Transport> {
    fn clone(&self) -> Self {
        Self {
            mcp_broker: self.mcp_broker.clone(),
            observation: self.observation.clone(),
            hooks: self.hooks.clone(),
            cfg: Rc::clone(&self.cfg),
            host: Rc::clone(&self.host),
            writer: self.writer.clone(),
            outbound: Arc::clone(&self.outbound),
            legacy_urls: Rc::clone(&self.legacy_urls),
            connection: Rc::clone(&self.connection),
            workspace_root: self.workspace_root.clone(),
            workspace_access: self.workspace_access.clone(),
            context_limits: self.context_limits,
            session: self.session.clone(),
            subagent_provider: Arc::clone(&self.subagent_provider),
            lifecycle: self.lifecycle.clone(),
        }
    }
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalOutcome {
    /// The turn ran to a stop the client is told about.
    StopReason(StopReason),
    /// The turn stopped and its provider usage can be reported to the client.
    StopReasonWithUsage(StopReason, ProviderUsage),
    /// Exact successful response replayed by an execution policy.
    Response(serde_json::Value),
    /// The turn could not run, and the request is answered with an error.
    RpcError(RpcError),
}

impl TerminalOutcome {
    /// A turn that stopped for `reason`, with its usage when any was reported.
    #[must_use]
    pub const fn ended(reason: StopReason, usage: ProviderUsage) -> Self {
        if usage.is_reported() {
            Self::StopReasonWithUsage(reason, usage)
        } else {
            Self::StopReason(reason)
        }
    }

    /// What `promptWorkerMain` publishes when the handler itself failed.
    #[must_use]
    pub fn from_failure(error: &PromptError) -> Self {
        Self::RpcError(RpcError::new(error_code::INTERNAL_ERROR, error.to_string()))
    }
}

/// Runs one turn to its end.
///
/// The turn writes frames and awaits the client through the handles it is
/// given, all on the thread that owns the connection, so the future is not
/// `Send`.
#[async_trait(?Send)]
pub trait PromptHandler<Transport: 'static> {
    /// Runs the turn `request` asks for in `handles`' session and says how it
    /// ended.
    ///
    /// # Errors
    ///
    /// Returns [`PromptError::Unsupported`] when nothing here runs a turn.
    async fn handle_prompt(
        &self,
        handles: PromptHandles<Transport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError>;
}

/// A host that runs no turns.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoPromptHandler;

#[async_trait(?Send)]
impl<Transport: 'static> PromptHandler<Transport> for NoPromptHandler {
    async fn handle_prompt(
        &self,
        handles: PromptHandles<Transport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        let _ = (handles, request);
        Err(PromptError::Unsupported)
    }
}

#[cfg(test)]
mod tests;
