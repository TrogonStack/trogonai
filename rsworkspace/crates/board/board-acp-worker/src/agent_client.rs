#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use acp_nats::ClientHandler;
use agent_client_protocol::v1::schema::{
    ContentBlock, PermissionOption, PermissionOptionKind, RequestPermissionOutcome, RequestPermissionRequest,
    RequestPermissionResponse, SelectedPermissionOutcome, SessionNotification, SessionUpdate,
};
use tracing::info;

/// How the worker answers an agent's permission request. Nobody watches a
/// worker's session, so the answer is decided up front.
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
/// permission requests by policy. Text for a session that is not open, such
/// as one already taken after a cancel, is dropped.
pub struct TaskClient {
    policy: PermissionPolicy,
    texts: Mutex<HashMap<String, String>>,
}

impl TaskClient {
    pub fn new(policy: PermissionPolicy) -> Self {
        Self {
            policy,
            texts: Mutex::new(HashMap::new()),
        }
    }

    /// Start keeping the text the agent writes in `session`.
    pub fn open(&self, session: &str) {
        self.texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.to_owned(), String::new());
    }

    /// The text the agent wrote in `session`, which is then closed.
    pub fn take_text(&self, session: &str) -> String {
        self.texts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session)
            .unwrap_or_default()
    }
}

#[async_trait::async_trait]
impl ClientHandler for TaskClient {
    async fn request_permission(
        &self,
        args: RequestPermissionRequest,
    ) -> agent_client_protocol::Result<RequestPermissionResponse> {
        let outcome = self.policy.choose(&args.options);
        info!(session_id = %args.session_id, policy = ?self.policy, outcome = ?outcome, "Answered an agent permission request");
        Ok(RequestPermissionResponse::new(outcome))
    }

    async fn session_notification(&self, args: SessionNotification) -> agent_client_protocol::Result<()> {
        if let SessionUpdate::AgentMessageChunk(chunk) = args.update
            && let ContentBlock::Text(text) = chunk.content
        {
            let mut texts = self.texts.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(buffer) = texts.get_mut(&*args.session_id.0) {
                buffer.push_str(&text.text);
            }
        }
        Ok(())
    }
}
