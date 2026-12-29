//! One-shot text-only [`acp_nats::AgentHandler`] for a Peer-framed managed prompt.
//!
//! An enrolled Ready owner connects this handler to `acp-nats-agent` with a
//! restricted NATS client. The handler admits exactly one `session/prompt` for
//! the bound Session and Peer message identity, runs the owner callback once,
//! and emits at most one matching agent text notification. It does not
//! authenticate, create Sessions, approve tools, or provision streams.

#[cfg(test)]
mod tests;

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::time::Duration;

use acp_nats::{AcpPrefix, AcpSessionId, AgentHandler, ClientHandler, NatsClientProxy};
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock, ContentChunk, InitializeRequest,
    InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, SessionNotification,
    SessionUpdate, StopReason,
};
use agent_client_protocol::{Error, ErrorCode, Result};
use tokio::sync::Notify;
use trogon_peer::MessageId;

use crate::acp_turn::peer_message_id;

type OnPrompt = Box<dyn FnOnce(String) -> Pin<Box<dyn Future<Output = std::result::Result<String, ()>> + Send>> + Send>;

enum Slot {
    Ready(OnPrompt),
    Running,
    Done,
}

/// Production one-shot text-only ACP agent for one managed Peer prompt.
pub struct ManagedPromptAgent<N = NatsClientProxy<async_nats::Client>> {
    session_id: AcpSessionId,
    message_id: MessageId,
    client: N,
    expected_text: String,
    slot: Mutex<Slot>,
    cancel: Notify,
}

impl ManagedPromptAgent<NatsClientProxy<async_nats::Client>> {
    /// Bind one validated Session and Peer message identity to a restricted
    /// NATS client/prefix. `on_prompt` receives the framed prompt body once.
    pub fn new<F, Fut>(
        session_id: AcpSessionId,
        message_id: MessageId,
        nats: async_nats::Client,
        prefix: AcpPrefix,
        expected_text: String,
        on_prompt: F,
    ) -> Self
    where
        F: FnOnce(String) -> Fut + Send + 'static,
        Fut: Future<Output = std::result::Result<String, ()>> + Send + 'static,
    {
        let proxy = NatsClientProxy::new(nats, session_id.clone(), prefix, Duration::from_secs(5));
        Self::with_client(session_id, message_id, proxy, expected_text, on_prompt)
    }
}

impl<N> ManagedPromptAgent<N> {
    pub(crate) fn with_client<F, Fut>(
        session_id: AcpSessionId,
        message_id: MessageId,
        client: N,
        expected_text: String,
        on_prompt: F,
    ) -> Self
    where
        F: FnOnce(String) -> Fut + Send + 'static,
        Fut: Future<Output = std::result::Result<String, ()>> + Send + 'static,
    {
        Self {
            session_id,
            message_id,
            client,
            expected_text,
            slot: Mutex::new(Slot::Ready(Box::new(move |text| Box::pin(on_prompt(text))))),
            cancel: Notify::new(),
        }
    }

    fn admit_session(&self, session_id: &agent_client_protocol::v1::schema::SessionId) -> Result<()> {
        if session_id.to_string() == self.session_id.as_str() {
            return Ok(());
        }
        Err(Error::new(
            ErrorCode::INVALID_PARAMS,
            "Session is not admitted on this agent",
        ))
    }

    fn require_peer_meta(&self, meta: Option<&agent_client_protocol::v1::schema::Meta>) -> Result<()> {
        let Some(meta) = meta else {
            return Err(invalid_prompt());
        };
        match peer_message_id(meta) {
            Some(id) if id == self.message_id.as_str() => Ok(()),
            _ => Err(invalid_prompt()),
        }
    }

    fn take_callback(&self) -> Result<OnPrompt> {
        let mut slot = self.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match std::mem::replace(&mut *slot, Slot::Running) {
            Slot::Ready(callback) => Ok(callback),
            Slot::Running => Err(Error::new(ErrorCode::INVALID_REQUEST, "Prompt already in progress")),
            Slot::Done => {
                *slot = Slot::Done;
                Err(unavailable())
            }
        }
    }

    // Cancellation and the decision to publish share one transition. Once
    // publication wins, a late cancel cannot retract an in-flight notification.
    fn finish_running(&self) -> bool {
        let mut slot = self.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*slot, Slot::Running) {
            *slot = Slot::Done;
            true
        } else {
            false
        }
    }
}

fn exact_text(blocks: &[ContentBlock]) -> Result<String> {
    match blocks {
        [ContentBlock::Text(text)] if !text.text.trim().is_empty() => Ok(text.text.clone()),
        _ => Err(invalid_prompt()),
    }
}

fn invalid_prompt() -> Error {
    Error::new(ErrorCode::INVALID_PARAMS, "invalid prompt")
}

fn unavailable() -> Error {
    Error::new(ErrorCode::INTERNAL_ERROR, "prompt unavailable")
}

fn failed() -> Error {
    Error::new(ErrorCode::INTERNAL_ERROR, "turn failed")
}

#[async_trait::async_trait]
impl<N> AgentHandler for ManagedPromptAgent<N>
where
    N: ClientHandler + Sync,
{
    async fn initialize(&self, _args: InitializeRequest) -> Result<InitializeResponse> {
        Err(Error::method_not_found())
    }

    async fn authenticate(&self, _args: AuthenticateRequest) -> Result<AuthenticateResponse> {
        Err(Error::method_not_found())
    }

    async fn new_session(&self, _args: NewSessionRequest) -> Result<NewSessionResponse> {
        Err(Error::method_not_found())
    }

    async fn prompt(&self, args: PromptRequest) -> Result<PromptResponse> {
        self.admit_session(&args.session_id)?;
        let text = exact_text(&args.prompt)?;
        self.require_peer_meta(args.meta.as_ref())?;
        if self.expected_text != text {
            return Err(invalid_prompt());
        }
        let on_prompt = self.take_callback()?;
        // Admission proves only the exact framed request reached its bound handler.
        tracing::info!(target: "trogon_team_rpc::handoff", { "trogonai.peer.stage" = %"prompt_admitted" }, "managed prompt admitted");

        let outcome = tokio::select! {
            biased;
            () = self.cancel.notified() => return Ok(PromptResponse::new(StopReason::Cancelled)),
            result = on_prompt(text) => result,
        };
        if !self.finish_running() {
            return Ok(PromptResponse::new(StopReason::Cancelled));
        }
        let reply = outcome.map_err(|()| failed())?;
        if reply.trim().is_empty() {
            return Err(failed());
        }
        let notification = SessionNotification::new(
            self.session_id.as_str().to_owned(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(reply))),
        );
        self.client
            .session_notification(notification)
            .await
            .map_err(|_| failed())?;
        Ok(PromptResponse::new(StopReason::EndTurn))
    }

    async fn cancel(&self, args: CancelNotification) -> Result<()> {
        if args.session_id.to_string() != self.session_id.as_str() {
            return Ok(());
        }
        if self.finish_running() {
            self.cancel.notify_one();
        }
        Ok(())
    }
}
