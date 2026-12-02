#[cfg(test)]
mod tests;

use agent_client_protocol::ErrorCode;
use agent_client_protocol::v1::schema::{InitializeResponse, McpServer};
use std::fmt::Write as _;
use trogon_channel::AgentPortError;

use {
    acp_nats::AgentHandler,
    agent_client_protocol::v1::schema::{
        CancelNotification, CloseSessionRequest, ContentBlock, NewSessionRequest, PromptRequest, StopReason,
        TextContent,
    },
    std::path::PathBuf,
    std::sync::Arc,
    tracing::{info, warn},
    trogon_channel::{
        AgentPort, AgentSessionId, ConversationRecord, InboundEvent, PromptOutcome, ReleaseReason, ReleaseStep,
        SessionRelease,
    },
};

pub type AcpBridge =
    acp_nats::Bridge<async_nats::Client, trogon_std::time::SystemClock, trogon_nats::jetstream::NatsJetStreamClient>;

#[derive(Debug, thiserror::Error)]
pub enum AcpPortError {
    #[error("agent request failed: {0}")]
    Rpc(agent_client_protocol::Error),
    #[error(transparent)]
    SessionId(#[from] trogon_channel::AgentSessionIdError),
}

impl AgentPortError for AcpPortError {
    fn is_session_lost(&self) -> bool {
        // ACP has no session-not-found code. The acp-nats bridge maps every
        // transport failure and timeout to `InternalError` and passes
        // agent-returned errors through untouched, which narrows it to the codes
        // an agent plausibly uses to reject an unknown session id: the session
        // id is a parameter, so `InvalidParams` is the likeliest, and it is also
        // how an agent rejects a prompt it dislikes for any other reason.
        //
        // Kept deliberately broad. The caller treats this as a hint and keeps a
        // fresh session only once it has answered, so a false positive costs one
        // unused session, whereas a false negative would leave the conversation
        // pinned to a session the agent has forgotten, failing every future
        // message rather than just this one.
        match self {
            Self::Rpc(error) => matches!(error.code, ErrorCode::INVALID_PARAMS | ErrorCode::RESOURCE_NOT_FOUND),
            Self::SessionId(_) => false,
        }
    }
}

/// A session lifecycle method whose availability an agent declares at
/// initialize. ACP requires the client to check before calling one, so nothing
/// in this port reaches for a lifecycle method without asking
/// [`SessionMethods`] first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMethod {
    Load,
    List,
    Delete,
    Resume,
    Close,
    AdditionalDirectories,
}

impl SessionMethod {
    const ALL: [Self; 6] = [
        Self::Load,
        Self::List,
        Self::Delete,
        Self::Resume,
        Self::Close,
        Self::AdditionalDirectories,
    ];

    fn wire_name(self) -> &'static str {
        match self {
            Self::Load => "session/load",
            Self::List => "session/list",
            Self::Delete => "session/delete",
            Self::Resume => "session/resume",
            Self::Close => "session/close",
            Self::AdditionalDirectories => "additionalDirectories",
        }
    }
}

/// What the agent said it can do with sessions, captured once from the
/// `initialize` response. Every capability in ACP is present-means-supported,
/// which is easy to invert by accident; reading them through one value object
/// keeps that decision in a single place.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionMethods {
    load: bool,
    list: bool,
    delete: bool,
    resume: bool,
    close: bool,
    additional_directories: bool,
}

impl SessionMethods {
    #[must_use]
    pub fn advertised(response: &InitializeResponse) -> Self {
        let sessions = &response.agent_capabilities.session_capabilities;
        Self {
            load: response.agent_capabilities.load_session,
            list: sessions.list.is_some(),
            delete: sessions.delete.is_some(),
            resume: sessions.resume.is_some(),
            close: sessions.close.is_some(),
            additional_directories: sessions.additional_directories.is_some(),
        }
    }

    #[must_use]
    pub fn supports(self, method: SessionMethod) -> bool {
        match method {
            SessionMethod::Load => self.load,
            SessionMethod::List => self.list,
            SessionMethod::Delete => self.delete,
            SessionMethod::Resume => self.resume,
            SessionMethod::Close => self.close,
            SessionMethod::AdditionalDirectories => self.additional_directories,
        }
    }
}

impl std::fmt::Display for SessionMethods {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        for method in SessionMethod::ALL {
            if !self.supports(method) {
                continue;
            }
            if !first {
                f.write_str(", ")?;
            }
            f.write_str(method.wire_name())?;
            first = false;
        }
        if first {
            f.write_str("none")?;
        }
        Ok(())
    }
}

/// The ACP implementation of [`AgentPort`]: forwards session/prompt calls
/// through the acp-nats Bridge. Streamed agent output does not come back
/// through this port; it arrives at the bridge's ACP client half
/// ([`BufferedRenderClient`](crate::BufferedRenderClient)) as session
/// notifications.
pub struct AcpPort {
    bridge: Arc<AcpBridge>,
    agent_cwd: PathBuf,
    methods: SessionMethods,
    /// Offered to every session it opens: the media tool, when configured.
    mcp_servers: Vec<McpServer>,
}

impl AcpPort {
    pub fn new(
        bridge: Arc<AcpBridge>,
        agent_cwd: PathBuf,
        methods: SessionMethods,
        mcp_servers: Vec<McpServer>,
    ) -> Self {
        Self {
            bridge,
            agent_cwd,
            methods,
            mcp_servers,
        }
    }

    async fn cancel_id(&self, session_id: &str) -> Result<(), AcpPortError> {
        self.bridge
            .cancel(CancelNotification::new(session_id.to_string()))
            .await
            .map_err(AcpPortError::Rpc)
    }

    /// The release ladder, walked against a session named the way the agent
    /// named it. [`AgentPort::release_session`] is the same walk over a session
    /// the bridge can hold; this one also serves the session it cannot, which
    /// has no [`AgentSessionId`] to be passed as.
    async fn release_id(&self, session_id: &str, reason: ReleaseReason) -> SessionRelease {
        let cancelled = match self.cancel_id(session_id).await {
            Ok(()) => ReleaseStep::Done,
            Err(error) => {
                warn!(session = %session_id, reason = ?reason, error = %error, "Cancel failed while releasing session");
                ReleaseStep::Failed
            }
        };

        let closed = if self.methods.supports(SessionMethod::Close) {
            match self
                .bridge
                .close_session(CloseSessionRequest::new(session_id.to_string()))
                .await
            {
                Ok(_) => ReleaseStep::Done,
                Err(error) => {
                    warn!(session = %session_id, reason = ?reason, error = %error, "Close failed while releasing session");
                    ReleaseStep::Failed
                }
            }
        } else {
            info!(session = %session_id, "Agent does not advertise session/close; releasing without it");
            ReleaseStep::Unsupported
        };

        SessionRelease { cancelled, closed }
    }
}

/// Human-readable context prefix: the only part of the conversational
/// metadata a non-participating agent is guaranteed to see, since only prompt
/// text reaches the model. Each attachment follows the words on a line of its
/// own, named by its media key: the file is announced, not delivered, and the
/// key is what fetching it waits on (ADR#0044).
fn prompt_text(event: &InboundEvent) -> String {
    let body = event.text.as_deref().unwrap_or_default();
    let mut text = format!(
        "[{} message from {}]\n{}",
        event.endpoint.channel(),
        event.sender.display_name,
        body
    );
    for attachment in attachment_meta(event) {
        let _ = write!(text, "\n[attached {} ({}", attachment.kind.as_str(), attachment.mime);
        if let Some(size) = attachment.size {
            let _ = write!(text, ", {size} bytes");
        }
        let _ = write!(text, "): {}]", attachment.media_key);
    }
    text
}

/// Each attachment as the agent is told of it, in the text and in `_meta`
/// alike.
fn attachment_meta(event: &InboundEvent) -> impl Iterator<Item = AttachmentMeta<'_>> {
    event.attachments.iter().map(|attachment| AttachmentMeta {
        kind: attachment.kind,
        mime: attachment.mime.as_str(),
        size: attachment.size,
        media_key: trogon_channel::MediaKey::of(&event.endpoint, &attachment.platform_ref),
    })
}

/// The `chat` entry of `_meta`: where the message arrived, who sent it, and
/// when.
#[derive(serde::Serialize)]
struct ChatMeta<'a> {
    channel: &'a str,
    endpoint: String,
    sender: SenderMeta<'a>,
    message_ref: &'a str,
    occurred_at: i64,
}

#[derive(serde::Serialize)]
struct SenderMeta<'a> {
    platform_user_id: &'a str,
    display_name: &'a str,
}

/// One entry of `_meta.attachments`: the file as the platform described it,
/// and the key its outcome is recorded under in `channel_media_{prefix}`.
#[derive(serde::Serialize)]
struct AttachmentMeta<'a> {
    kind: trogon_channel::AttachmentKind,
    mime: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
    media_key: trogon_channel::MediaKey,
}

/// Structured twin of the context prefix, for agents that opt into reading
/// `_meta` (see the architecture doc's `_meta` convention).
fn prompt_meta(event: &InboundEvent) -> agent_client_protocol::v1::schema::Meta {
    let mut meta = serde_json::Map::new();
    let chat = ChatMeta {
        channel: event.endpoint.channel(),
        endpoint: event.endpoint.kv_key(),
        sender: SenderMeta {
            platform_user_id: event.sender.platform_user_id.as_str(),
            display_name: &event.sender.display_name,
        },
        message_ref: event.message_ref.as_str(),
        occurred_at: event.occurred_at,
    };
    if let Ok(chat) = serde_json::to_value(chat) {
        meta.insert("chat".to_string(), chat);
    }
    if !event.attachments.is_empty() {
        let attachments: Vec<_> = attachment_meta(event).collect();
        if let Ok(attachments) = serde_json::to_value(attachments) {
            meta.insert("attachments".to_string(), attachments);
        }
    }
    meta
}

impl AgentPort for AcpPort {
    type Error = AcpPortError;

    async fn create_session(&self, _conversation: &ConversationRecord) -> Result<AgentSessionId, Self::Error> {
        let response = self
            .bridge
            .new_session(NewSessionRequest::new(self.agent_cwd.clone()).mcp_servers(self.mcp_servers.clone()))
            .await
            .map_err(AcpPortError::Rpc)?;
        let minted = response.session_id.to_string();
        match AgentSessionId::new(&minted) {
            Ok(session) => Ok(session),
            // The agent is holding a session by the time it answers, so failing
            // here is not failing to create one: it is being handed one nothing
            // can ask for again. Nobody above the port can release what it
            // cannot name, and redelivery calls this again, so an id refused
            // without this would leave one live session per attempt at the
            // agent until the message is finally dropped.
            Err(error) => {
                let release = self.release_id(&minted, ReleaseReason::Unnamable).await;
                warn!(
                    session = %minted,
                    error = %error,
                    cancelled = ?release.cancelled,
                    closed = ?release.closed,
                    "Agent named a session this bridge cannot hold; released it instead"
                );
                Err(AcpPortError::SessionId(error))
            }
        }
    }

    async fn prompt(&self, session: &AgentSessionId, event: &InboundEvent) -> Result<PromptOutcome, Self::Error> {
        let mut request = PromptRequest::new(
            session.as_str().to_string(),
            vec![ContentBlock::Text(TextContent::new(prompt_text(event)))],
        );
        request.meta = Some(prompt_meta(event));

        let response = self.bridge.prompt(request).await.map_err(AcpPortError::Rpc)?;
        Ok(match response.stop_reason {
            StopReason::EndTurn => PromptOutcome::Completed,
            StopReason::Cancelled => PromptOutcome::Cancelled,
            StopReason::Refusal => PromptOutcome::Refused,
            _ => PromptOutcome::Truncated,
        })
    }

    async fn cancel(&self, session: &AgentSessionId) -> Result<(), Self::Error> {
        self.cancel_id(session.as_str()).await
    }

    /// Stop the turn first, then hand the session back. Cancel before close so
    /// an agent mid-turn is told to wind down rather than having the session
    /// pulled from under it; both steps are bounded by the bridge's operation
    /// timeout and neither can fail the release. Deleting is deliberately not
    /// part of this: the bridge is done with the session, which is not the same
    /// as the user asking for its history to be destroyed.
    async fn release_session(&self, session: &AgentSessionId, reason: ReleaseReason) -> SessionRelease {
        self.release_id(session.as_str(), reason).await
    }
}
