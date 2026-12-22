#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::sync::{Mutex, PoisonError};

use acp_nats::ClientHandler;
use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOption, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome, SessionNotification, SessionUpdate, ToolCallUpdateFields,
};
use tracing::info;
use trogon_sandbox_contract::LeaseId;

use crate::live_run::LiveRun;
use crate::{PermissionError, PermissionIdentity, PermissionResponder};

/// How an unattended worker answers an agent's permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionPolicy {
    /// Pick the agent's "reject once" option, so the agent can carry on
    /// without the action.
    Deny,
    /// Pick the agent's "allow once" option.
    Allow,
}

impl PermissionPolicy {
    fn choose(self, options: &[PermissionOption]) -> RequestPermissionOutcome {
        let preferred: &[PermissionOptionKind] = match self {
            Self::Deny => &[PermissionOptionKind::RejectOnce, PermissionOptionKind::RejectAlways],
            Self::Allow => &[PermissionOptionKind::AllowOnce, PermissionOptionKind::AllowAlways],
        };
        preferred
            .iter()
            .find_map(|kind| options.iter().find(|option| option.kind == *kind))
            .map_or(RequestPermissionOutcome::Cancelled, |option| {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option.option_id.clone()))
            })
    }
}

/// The worker's side of the ACP connection: keeps the text the agent writes
/// in each open session, to post as the task's result, and answers
/// permission requests by policy or through a supervised responder.
/// Updates for closed sessions are dropped.
///
/// A user message starts a new turn: the text kept is only the agent's since
/// the last one, so the history a `session/load` replays leaves the last
/// turn's prompt and answer (see [`TaskClient::take_turn`]).
pub struct TaskClient {
    policy: PermissionPolicy,
    texts: Mutex<HashMap<String, TurnText>>,
    broker: Option<Arc<dyn PermissionResponder>>,
    permission_epoch: Mutex<Option<u64>>,
    agent_name: OnceLock<String>,
    live_run: Mutex<Option<LiveRun>>,
    sandbox_lease: Option<LeaseId>,
    live_probes: OnceLock<async_nats::Client>,
}

/// The text of a session's latest turn: the user's message and the agent's
/// answer to it so far.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct TurnText {
    pub(crate) user: String,
    pub(crate) agent: String,
}

impl TaskClient {
    pub fn new(policy: PermissionPolicy) -> Self {
        Self {
            policy,
            texts: Mutex::new(HashMap::new()),
            broker: None,
            agent_name: OnceLock::new(),
            live_run: Mutex::new(None),
            sandbox_lease: None,
            permission_epoch: Mutex::new(None),
            live_probes: OnceLock::new(),
        }
    }

    pub(crate) fn in_sandbox(policy: PermissionPolicy, lease: LeaseId) -> Self {
        Self {
            sandbox_lease: Some(lease),
            ..Self::new(policy)
        }
    }

    pub fn with_broker(policy: PermissionPolicy, broker: Arc<dyn PermissionResponder>) -> Self {
        Self {
            broker: Some(broker),
            ..Self::new(policy)
        }
    }

    pub fn set_agent_info(&self, response: &agent_client_protocol::v1::schema::InitializeResponse) {
        if let Some(info) = response.agent_info.as_ref().filter(|info| !info.name.trim().is_empty()) {
            self.agent_name.get_or_init(|| info.name.clone());
        }
    }

    /// Answer Board's live-run probes over `nats` while a run is active, so
    /// Board can verify this process before it offers the run's terminal.
    /// Board must reach the same NATS account; otherwise it offers none.
    pub fn answer_live_probes(&self, nats: async_nats::Client) {
        let _ = self.live_probes.set(nats);
    }

    /// Where this client answers live-run probes, when it does.
    pub(crate) fn live_probes(&self) -> Option<async_nats::Client> {
        self.live_probes.get().cloned()
    }

    pub(crate) fn start_run(
        &self,
        session: &str,
        cwd: &std::path::Path,
    ) -> tokio::sync::watch::Receiver<board_client::trogonai::board::v1alpha1::TaskLiveRun> {
        let name = self.agent_name.get().map_or("ACP agent", String::as_str);
        let (run, updates) = LiveRun::start(session, cwd, name, self.sandbox_lease.clone());
        *self.live_run.lock().unwrap_or_else(PoisonError::into_inner) = Some(run);
        updates
    }

    pub(crate) fn end_run(&self) {
        self.live_run.lock().unwrap_or_else(PoisonError::into_inner).take();
    }

    pub fn bind_permission_epoch(&self, epoch: u64) {
        *self.permission_epoch.lock().unwrap_or_else(PoisonError::into_inner) = Some(epoch);
    }

    pub fn bind_permission_task(&self, task_id: &str, thread_id: &str) {
        if let Some(broker) = &self.broker {
            broker.bind_task(task_id, thread_id);
        }
    }

    pub fn clear_permission_epoch(&self) {
        *self.permission_epoch.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub fn cancel_permissions(&self) {
        if let Some(broker) = &self.broker {
            broker.cancel();
        }
    }

    /// Start keeping the text the agent writes in `session`.
    pub fn open(&self, session: &str) {
        self.texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.to_owned(), TurnText::default());
    }

    /// The text the agent wrote in `session` since the last user message,
    /// which is then closed.
    pub fn take_text(&self, session: &str) -> String {
        self.take_turn(session).agent
    }

    /// The last turn's user message and the agent's text since, after which
    /// `session` is closed.
    pub(crate) fn take_turn(&self, session: &str) -> TurnText {
        self.texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session)
            .unwrap_or_default()
    }
}

// Forward display metadata only. Raw tool input can contain credentials or file contents.
fn operation_summary(fields: &ToolCallUpdateFields) -> String {
    let mut details = Vec::new();
    if let Some(name) = fields.name.as_deref().filter(|name| !name.trim().is_empty()) {
        details.push(format!("Tool: {name}"));
    }
    if let Some(kind) = fields.kind.as_ref() {
        details.push(format!("Action: {kind:?}"));
    }
    if let Some(title) = fields.title.as_deref().filter(|title| !title.trim().is_empty()) {
        details.push(title.to_owned());
    }
    for location in fields.locations.iter().flatten() {
        let path = location.path.display();
        details.push(match location.line {
            Some(line) => format!("{path}:{line}"),
            None => path.to_string(),
        });
    }
    details.join("\n")
}

#[async_trait::async_trait]
impl ClientHandler for TaskClient {
    async fn request_permission(
        &self,
        args: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        let permission_epoch = *self.permission_epoch.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(broker) = &self.broker {
            let Some(epoch) = permission_epoch else {
                return Err(agent_client_protocol::Error::internal_error());
            };
            let identity = PermissionIdentity {
                epoch,
                session: args.session_id.to_string(),
                tool_call: args.tool_call.tool_call_id.to_string(),
            };
            let operation = operation_summary(&args.tool_call.fields);
            let choice = broker
                .request_with_context(identity, args.options, operation)
                .await
                .map_err(permission_error)?;
            let outcome = if choice.cancelled {
                RequestPermissionOutcome::Cancelled
            } else {
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(choice.option_id))
            };
            info!(session_id = %args.session_id, epoch, outcome = ?outcome, "Answered a supervised agent permission request");
            return Ok(RequestPermissionResponse::new(outcome));
        }
        let outcome = self.policy.choose(&args.options);
        info!(session_id = %args.session_id, policy = ?self.policy, outcome = ?outcome, "Answered an agent permission request");
        Ok(RequestPermissionResponse::new(outcome))
    }

    async fn session_notification(&self, args: SessionNotification) -> agent_client_protocol::Result<()> {
        if let Some(run) = self.live_run.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            run.observe(&args);
        }
        let (from_user, chunk) = match args.update {
            SessionUpdate::UserMessageChunk(chunk) => (true, chunk),
            SessionUpdate::AgentMessageChunk(chunk) => (false, chunk),
            _ => return Ok(()),
        };
        let ContentBlock::Text(text) = chunk.content else {
            return Ok(());
        };
        let mut texts = self.texts.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(turn) = texts.get_mut(&*args.session_id.0) else {
            return Ok(());
        };
        if from_user {
            // The first user chunk after the agent spoke starts a new turn.
            if !turn.agent.is_empty() {
                *turn = TurnText::default();
            }
            turn.user.push_str(&text.text);
        } else {
            turn.agent.push_str(&text.text);
        }
        Ok(())
    }
}

fn permission_error(error: PermissionError) -> agent_client_protocol::Error {
    match error {
        PermissionError::TimedOut | PermissionError::Cancelled | PermissionError::Replaced | PermissionError::Stale => {
            agent_client_protocol::Error::internal_error()
        }
        PermissionError::InvalidOption => agent_client_protocol::Error::invalid_params(),
    }
}
