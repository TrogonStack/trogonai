//! Production [`acp_nats_agent::AgentSideNatsConnection`] for Team handoff tests.
//!
//! Session/prompt handling, reply wiring, and subject/body Session protection stay
//! in the shipped agent server. Only the model answer is local test code. A
//! [`SessionGate`] binds the server to one Session so another well-formed Session
//! never reaches the model.

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use acp_nats::{
    AcpPrefix, AcpSessionId, AgentHandler, ClientHandler, NatsClientProxy, NatsJetStreamClient, ReqId, ResponseSubject,
    constants::SESSION_ID_HEADER,
    jetstream::provision::provision_streams,
    nats::{AcpStream, commands::PromptSubject},
    wire::encode_request,
};
use acp_nats_agent::{AdmitAll, AgentSideNatsConnection};
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock, ContentChunk, InitializeRequest,
    InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, SessionNotification,
    SessionUpdate, StopReason,
};
use anyhow::{Result, anyhow, ensure};
use async_nats::{Client, jetstream};
use futures::StreamExt;
use jsonrpc_nats::RequestId;
use tokio::{
    sync::{Mutex, oneshot},
    task::LocalSet,
    time::timeout,
};

use super::model;

const WAIT: Duration = Duration::from_secs(15);

// The transport header is a client name, not Session authority. Check the
// decoded Session before the model receives a prompt.
#[derive(Clone, Copy, Debug)]
struct SessionGate {
    session: &'static str,
}

impl SessionGate {
    const fn new(session: &'static str) -> Self {
        Self { session }
    }

    const fn session(self) -> &'static str {
        self.session
    }

    fn admit_session(self, session: &str) -> agent_client_protocol::Result<()> {
        if session == self.session {
            return Ok(());
        }
        Err(agent_client_protocol::Error::new(
            agent_client_protocol::ErrorCode::INVALID_PARAMS,
            "Session is not admitted on this agent",
        ))
    }
}

/// One authenticated ACP Session served by production agent-side NATS handling.
#[derive(Clone)]
pub(super) struct SessionServer {
    gate: SessionGate,
    prompts: Arc<AtomicUsize>,
    models: Arc<AtomicUsize>,
    expected: Arc<Mutex<Option<String>>>,
    replies: Arc<Mutex<Vec<String>>>,
}

impl SessionServer {
    pub(super) fn new(session: &'static str) -> Self {
        Self {
            gate: SessionGate::new(session),
            prompts: Arc::new(AtomicUsize::new(0)),
            models: Arc::new(AtomicUsize::new(0)),
            expected: Arc::new(Mutex::new(None)),
            replies: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub(super) fn prompts(&self) -> usize {
        self.prompts.load(Ordering::SeqCst)
    }

    pub(super) fn models(&self) -> usize {
        self.models.load(Ordering::SeqCst)
    }

    pub(super) async fn expect(&self, text: String) {
        *self.expected.lock().await = Some(text);
    }

    pub(super) async fn last_reply(&self) -> Result<String> {
        self.replies
            .lock()
            .await
            .last()
            .cloned()
            .ok_or_else(|| anyhow!("missing ACP reply"))
    }

    /// Serve `namespace` until `stop` resolves. Signals `ready` once the
    /// COMMANDS consumer is registered. Only [`SessionGate`]'s Session may call
    /// the model.
    pub(super) async fn serve(
        self,
        nats: Client,
        namespace: &'static str,
        ready: oneshot::Sender<()>,
        stop: oneshot::Receiver<()>,
    ) -> Result<()> {
        let prefix = AcpPrefix::new(namespace)?;
        let js = jetstream::new(nats.clone());
        provision_streams(&NatsJetStreamClient::new(js.clone()), &prefix).await?;
        let agent = HandoffAgent {
            nats: nats.clone(),
            prefix: prefix.clone(),
            gate: self.gate,
            prompts: self.prompts,
            models: self.models,
            expected: self.expected,
            replies: self.replies,
        };
        let (_connection, serving) = AgentSideNatsConnection::with_jetstream_gated_until(
            agent,
            AdmitAll,
            nats,
            NatsJetStreamClient::new(js.clone()),
            prefix.clone(),
            |task| {
                tokio::task::spawn_local(task);
            },
            async {
                let _ = stop.await;
            },
        );
        // Poll the server so the COMMANDS consumer is created before callers wait.
        let serving =
            tokio::task::spawn_local(
                async move { serving.await.map_err(|error| anyhow!("ACP server stopped: {error}")) },
            );
        wait_for_commands_consumer(&js, &prefix).await?;
        let _ = ready.send(());
        serving.await?
    }
}

/// Publish a prompt whose body names another Session than the subject. The
/// production server must refuse it before the handler runs.
pub(super) async fn reject_wrong_session(
    nats: &Client,
    namespace: &str,
    subject_session: &str,
    body_session: &str,
) -> Result<()> {
    let reply = publish_prompt(nats, namespace, subject_session, body_session).await?;
    let code = error_code(&reply)?;
    ensure!(
        code == "-32602",
        "expected invalid params for wrong Session, got {code}"
    );
    let body = String::from_utf8_lossy(&reply.payload);
    ensure!(
        body.contains("does not match subject session id"),
        "missing Session selector refusal"
    );
    Ok(())
}

/// Publish a well-formed prompt for `other` on `namespace`. The Session-bound
/// gate must refuse it before the model runs.
pub(super) async fn reject_unbound_session(nats: &Client, namespace: &str, other: &str) -> Result<()> {
    let reply = publish_prompt(nats, namespace, other, other).await?;
    let code = error_code(&reply)?;
    ensure!(
        code == "-32602",
        "expected invalid params for unbound Session, got {code}"
    );
    let body = String::from_utf8_lossy(&reply.payload);
    ensure!(
        body.contains("is not admitted on this agent"),
        "missing Session admission refusal"
    );
    Ok(())
}

/// Run `work` on a [`LocalSet`] so the agent connection can spawn `!Send` tasks.
pub(super) async fn on_local_set<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    LocalSet::new().run_until(work).await
}

struct HandoffAgent {
    nats: Client,
    prefix: AcpPrefix,
    gate: SessionGate,
    prompts: Arc<AtomicUsize>,
    models: Arc<AtomicUsize>,
    expected: Arc<Mutex<Option<String>>>,
    replies: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl AgentHandler for HandoffAgent {
    async fn initialize(&self, _args: InitializeRequest) -> agent_client_protocol::Result<InitializeResponse> {
        Err(agent_client_protocol::Error::method_not_found())
    }

    async fn authenticate(&self, _args: AuthenticateRequest) -> agent_client_protocol::Result<AuthenticateResponse> {
        Err(agent_client_protocol::Error::method_not_found())
    }

    async fn new_session(&self, _args: NewSessionRequest) -> agent_client_protocol::Result<NewSessionResponse> {
        Err(agent_client_protocol::Error::method_not_found())
    }

    async fn prompt(&self, args: PromptRequest) -> agent_client_protocol::Result<PromptResponse> {
        self.gate.admit_session(args.session_id.to_string().as_str())?;
        self.prompts.fetch_add(1, Ordering::SeqCst);
        match answer(self, args).await {
            Ok(()) => Ok(PromptResponse::new(StopReason::EndTurn)),
            Err(error) => Err(agent_client_protocol::Error::new(
                agent_client_protocol::ErrorCode::INTERNAL_ERROR,
                error.to_string(),
            )),
        }
    }

    async fn cancel(&self, _args: CancelNotification) -> agent_client_protocol::Result<()> {
        Ok(())
    }
}

async fn answer(agent: &HandoffAgent, prompt: PromptRequest) -> Result<()> {
    let text = prompt_text(&prompt)?;
    ensure!(text.contains("untrusted"), "missing trust boundary");
    let payload: serde_json::Value =
        serde_json::from_str(text.lines().last().ok_or_else(|| anyhow!("missing peer frame"))?)?;
    let expected = agent
        .expected
        .lock()
        .await
        .clone()
        .ok_or_else(|| anyhow!("missing expected peer text"))?;
    ensure!(
        payload["messages"][0]["text"].as_str() == Some(expected.as_str()),
        "unexpected peer text"
    );
    agent.models.fetch_add(1, Ordering::SeqCst);
    let reply = model::respond(agent.gate.session(), text).await?;
    let session = AcpSessionId::new(agent.gate.session())?;
    let proxy = NatsClientProxy::new(
        agent.nats.clone(),
        session,
        agent.prefix.clone(),
        Duration::from_secs(3),
    );
    proxy
        .session_notification(SessionNotification::new(
            agent.gate.session().to_owned(),
            SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(reply.clone()))),
        ))
        .await?;
    agent.replies.lock().await.push(reply);
    Ok(())
}

fn prompt_text(prompt: &PromptRequest) -> Result<&str> {
    prompt
        .prompt
        .iter()
        .find_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .ok_or_else(|| anyhow!("missing assignment"))
}

async fn publish_prompt(
    nats: &Client,
    namespace: &str,
    subject_session: &str,
    body_session: &str,
) -> Result<async_nats::Message> {
    let prefix = AcpPrefix::new(namespace)?;
    let session = AcpSessionId::new(subject_session)?;
    let js = jetstream::new(nats.clone());
    let mut replies = nats.subscribe(ResponseSubject::new(&prefix, &session)).await?;
    nats.flush().await?;
    let req_id = ReqId::new();
    let request = PromptRequest::new(body_session.to_owned(), Vec::new());
    let encoded = encode_request(
        "session/prompt",
        RequestId::String(req_id.as_str().to_owned()),
        &request,
    )?;
    let mut headers = encoded.headers;
    headers.insert(SESSION_ID_HEADER, session.as_str());
    js.publish_with_headers(PromptSubject::new(&prefix, &session), headers, encoded.body)
        .await?
        .await?;
    timeout(WAIT, replies.next())
        .await?
        .ok_or_else(|| anyhow!("missing Session refusal"))
}

fn error_code(reply: &async_nats::Message) -> Result<String> {
    reply
        .headers
        .as_ref()
        .and_then(|headers| headers.get("Jsonrpc-Error-Code"))
        .map(|value| value.as_str().to_owned())
        .ok_or_else(|| anyhow!("missing JSON-RPC error code"))
}

async fn wait_for_commands_consumer(js: &jetstream::Context, prefix: &AcpPrefix) -> Result<()> {
    let name = AcpStream::Commands.stream_name(prefix);
    timeout(WAIT, async {
        loop {
            let mut stream = js.get_stream(&name).await?;
            if stream.info().await?.state.consumer_count > 0 {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow!("COMMANDS consumer never appeared for {}", prefix.as_str()))?
}
