//! Run a Peer-triggered turn on an existing native ACP Session over acp-nats.
//!
//! `connect` binds a real [`acp_nats::Bridge`] and client proxy to one Session
//! that the worker already owns. It does not create sessions, approve tools, or
//! offer filesystem access. Drop aborts the client proxy so streaming intake
//! cannot outlive the adapter.

mod client;
mod constants;
mod error;
mod form_slot;
mod post_form;
mod prompt_text;
mod review_focus;
mod review_form;

pub(crate) use prompt_text::{peer_message_id, prompt_meta};

#[cfg(test)]
mod live_tests;

use std::sync::Arc;

use acp_nats::boundary::AbortOnDrop;
use acp_nats::{AcpPrefix, AcpSessionId, AgentHandler as _, Bridge, Config, NatsAuth, NatsConfig};
use agent_client_protocol::v1::schema::{CancelNotification, ContentBlock, PromptRequest, StopReason, TextContent};
use anyhow::{Result, bail};
use client::TurnClient;
use error::{AcpTurnError, redact_agent_error};
pub use post_form::request_registered_post;
pub(crate) use prompt_text::{frame_prompt, frame_prompt_with_review};
pub use review_focus::ReviewFocus;
use std::time::Duration;
use trogon_peer::MessageId;

use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_std::time::SystemClock;

type TurnBridge = Bridge<async_nats::Client, SystemClock, NatsJetStreamClient>;

/// Client for one dedicated native ACP Session used by managed Peer turns.
pub struct AcpTurn {
    session_id: AcpSessionId,
    bridge: Arc<TurnBridge>,
    client: Arc<TurnClient>,
    busy: bool,
    client_task: AbortOnDrop<()>,
}

#[cfg(test)]
impl AcpTurn {
    fn set_busy_for_test(&mut self, busy: bool) {
        self.busy = busy;
    }
}

impl AcpTurn {
    /// Bind to an already authenticated NATS client, ACP prefix, and native
    /// Session ID. Streams must already exist for the prefix; this adapter does
    /// not provision them or open a new Session.
    ///
    /// The client proxy runs on the multi-threaded runtime (`tokio::spawn`); no
    /// `LocalSet` is required. Credentials stay on the supplied NATS client.
    pub async fn connect(client: async_nats::Client, prefix: &str, session_id: &str) -> Result<Self> {
        let prefix = AcpPrefix::new(prefix).map_err(|_| AcpTurnError::InvalidPrefix)?;
        let session_id = AcpSessionId::new(session_id).map_err(|_| AcpTurnError::InvalidSession)?;
        // The bridge uses the supplied authenticated connection for every operation.
        let config = Config::new(prefix, NatsConfig::new(Vec::new(), NatsAuth::None))
            .with_prompt_timeout(Duration::from_secs(105));
        let js = NatsJetStreamClient::new(async_nats::jetstream::new(client.clone()));
        let meter = opentelemetry::global::meter("trogon-team-rpc.acp_turn");
        let bridge = Arc::new(Bridge::new(client.clone(), js, SystemClock, &meter, config));
        let turn_client = Arc::new(TurnClient::new(session_id.as_str()));
        let client_task = AbortOnDrop::new(tokio::spawn(acp_nats::client::run(
            client,
            turn_client.clone(),
            bridge.clone(),
        )));
        // The feed skips updates already present at startup. Do not
        // dispatch a fast turn before the consumer has its cursor.
        tokio::time::timeout(Duration::from_secs(5), turn_client.ready.notified())
            .await
            .map_err(|_| AcpTurnError::ClientStopped)?;
        if client_task.is_finished() {
            bail!(AcpTurnError::ClientStopped);
        }
        Ok(Self {
            session_id,
            bridge,
            client: turn_client,
            busy: false,
            client_task,
        })
    }

    /// Prompt the bound Session with Peer message identity and untrusted text.
    ///
    /// A trusted host instruction overrides PeerContext acknowledgment guidance:
    /// the worker owns acknowledgment and correlated reply transport, while tool
    /// approval requirements stay in force. Concurrent prompts on the same
    /// adapter are rejected. Timeouts cancel the Session turn and discard
    /// partial text.
    pub async fn prompt(&mut self, message_id: &str, text: &str) -> Result<String> {
        self.prompt_framed(message_id, frame_prompt(text)).await
    }

    /// Prompt with a validated signed review focus ahead of the untrusted frame.
    ///
    /// Uses the same message identity `_meta` as [`Self::prompt`]. The focus is
    /// a trusted host instruction only; it never grants tools or weakens
    /// approval requirements.
    pub async fn prompt_with_review(&mut self, message_id: &str, text: &str, focus: ReviewFocus) -> Result<String> {
        self.prompt_framed(message_id, frame_prompt_with_review(text, focus))
            .await
    }

    /// Permit the bound Session to ask once for a signed review focus during
    /// this prompt. The answer future is polled only for the exact closed form.
    /// An agent may finish without asking. Use pre-prompt review for a required decision.
    pub async fn prompt_with_elicitation(
        &mut self,
        message_id: &str,
        text: &str,
        review: impl Future<Output = Result<Option<ReviewFocus>>>,
    ) -> Result<String> {
        let message_id = self.start(message_id)?;
        let outcome = self
            .prompt_with_form(
                &message_id,
                text,
                constants::META_REVIEW_NONCE,
                self.client.review.open(),
                review,
            )
            .await;
        self.busy = false;
        outcome
    }

    /// Permit the bound Session to ask once for a registered channel post during
    /// this prompt. Opt-in only: the post window is separate from review, and
    /// dispatch is polled only after a valid claim. Failures stay redacted.
    pub async fn prompt_with_registered_post(
        &mut self,
        message_id: &str,
        text: &str,
        post: crate::RegisteredChannelPost<'_>,
    ) -> Result<String> {
        post.require_turn(self.session_id.as_str(), message_id)?;
        let message_id = self.start(message_id)?;
        let outcome = self
            .prompt_with_form(
                &message_id,
                text,
                constants::META_POST_NONCE,
                self.client.post.open(),
                async { Ok(post.post_for_session().await.is_ok()) },
            )
            .await;
        self.busy = false;
        outcome
    }

    async fn prompt_with_form<T>(
        &self,
        message_id: &MessageId,
        text: &str,
        nonce_key: &str,
        mut window: form_slot::Window<'_, T>,
        action: impl Future<Output = Result<T>>,
    ) -> Result<String> {
        let prompt = self.run_prompt(message_id, frame_prompt(text), Some((nonce_key, &window.nonce)));
        let respond = async {
            let answer = (&mut window.requested).await.map_err(|_| AcpTurnError::ClientStopped)?;
            let value = action.await?;
            let resume = (window.can_resume)(&value);
            answer.send(value).map_err(|_| AcpTurnError::ClientStopped)?;
            if !resume {
                return Err(AcpTurnError::Failed.into());
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::pin!(prompt);
        tokio::select! {
            biased;
            result = &mut prompt => window.finish_without_answer(result),
            result = respond => match result {
                Ok(()) => prompt.await,
                Err(error) => {
                    self.cleanup_failed_turn().await;
                    Err(error)
                }
            }
        }
    }

    fn start(&mut self, message_id: &str) -> Result<MessageId> {
        if self.busy {
            bail!(AcpTurnError::Busy);
        }
        let message_id = MessageId::new(message_id).map_err(|_| AcpTurnError::InvalidMessageId)?;
        if self.client_task.is_finished() {
            bail!(AcpTurnError::ClientStopped);
        }
        self.busy = true;
        Ok(message_id)
    }

    pub(crate) async fn prompt_framed(&mut self, message_id: &str, body: String) -> Result<String> {
        let message_id = self.start(message_id)?;
        let outcome = self.run_prompt(&message_id, body, None).await;
        self.busy = false;
        outcome
    }

    async fn run_prompt(&self, message_id: &MessageId, body: String, nonce: Option<(&str, &str)>) -> Result<String> {
        self.client.begin_turn();
        let mut meta = prompt_meta(message_id);
        if let Some((key, value)) = nonce {
            meta.insert(key.to_owned(), serde_json::Value::String(value.to_owned()));
        }
        let request = PromptRequest::new(
            self.session_id.as_str().to_owned(),
            vec![ContentBlock::Text(TextContent::new(body))],
        )
        .meta(meta);

        let response = match self.bridge.prompt(request).await {
            Ok(response) => response,
            Err(error) => {
                self.cleanup_failed_turn().await;
                bail!(redact_agent_error(&error));
            }
        };

        match response.stop_reason {
            StopReason::EndTurn => {
                let reply = self.client.take_text();
                if reply.trim().is_empty() {
                    bail!(AcpTurnError::EmptyReply);
                }
                Ok(reply)
            }
            StopReason::Cancelled => {
                self.client.discard();
                bail!(AcpTurnError::Cancelled);
            }
            StopReason::Refusal => {
                self.client.discard();
                bail!(AcpTurnError::Refused);
            }
            _ => {
                self.client.discard();
                bail!(AcpTurnError::Failed);
            }
        }
    }

    async fn cleanup_failed_turn(&self) {
        self.client.discard();
        let _ = self
            .bridge
            .cancel(CancelNotification::new(self.session_id.as_str().to_owned()))
            .await;
        self.bridge.drain_background_tasks().await;
    }
}

impl Drop for AcpTurn {
    fn drop(&mut self) {
        self.client.discard();
        // AbortOnDrop aborts the client proxy. Best-effort cancel is skipped on
        // drop: the NATS client may already be draining, and cancel is async.
    }
}

#[cfg(test)]
mod tests;
