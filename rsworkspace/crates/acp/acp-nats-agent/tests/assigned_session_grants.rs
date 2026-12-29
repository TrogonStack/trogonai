//! TLS proof that [`AgentPermissions::for_assigned_session`] admits a real
//! prompt on production [`AgentSideNatsConnection::with_jetstream_gated_until`]
//! and refuses wrong-prefix traffic and protected resource writes.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use acp_nats::jetstream::provision::provision_selected_streams;
use acp_nats::nats::commands::PromptSubject;
use acp_nats::nats::{AcpStream, client_ops};
use acp_nats::wire::encode_request;
use acp_nats::{
    AcpPrefix, AcpSessionId, AgentHandler, NatsJetStreamClient, ReqId, ResponseSubject, constants::SESSION_ID_HEADER,
};
use acp_nats_agent::{AdmitAll, AgentPermissions, AgentSideNatsConnection};
use agent_client_protocol::Result;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, ContentBlock, InitializeRequest, InitializeResponse,
    NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, StopReason,
};
use async_nats::ServerError;
use async_nats::jetstream;
use futures::StreamExt;
use jsonrpc_nats::RequestId;
use nkeys::KeyPair;
use serde_json::json;
use tokio::sync::mpsc::{self, Receiver};
use tokio::task::LocalSet;
use trogon_nats::{NKeySeed, NatsAuth, test_support::TlsTestServer};

const WAIT: Duration = Duration::from_secs(15);
const PROBE: Duration = Duration::from_secs(2);
const PREFIX: &str = "checkout_reviewer";
const OTHER_PREFIX: &str = "checkout_lead";
const SESSION: &str = "session-remy";
const INBOX_PREFIX: &str = "_INBOX.demo.acp.checkout_reviewer";

#[derive(Clone, Default)]
struct PromptAgent {
    answered: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl AgentHandler for PromptAgent {
    async fn initialize(&self, args: InitializeRequest) -> Result<InitializeResponse> {
        Ok(InitializeResponse::new(args.protocol_version))
    }

    async fn authenticate(&self, _args: AuthenticateRequest) -> Result<AuthenticateResponse> {
        Ok(AuthenticateResponse::new())
    }

    async fn new_session(&self, _args: NewSessionRequest) -> Result<NewSessionResponse> {
        Ok(NewSessionResponse::new(SESSION))
    }

    async fn prompt(&self, args: PromptRequest) -> Result<PromptResponse> {
        let text = args
            .prompt
            .iter()
            .find_map(|block| match block {
                ContentBlock::Text(text) => Some(text.text.as_str()),
                _ => None,
            })
            .unwrap_or_default();
        assert_eq!(text, "assigned-session-prompt");
        self.answered.store(true, Ordering::SeqCst);
        Ok(PromptResponse::new(StopReason::EndTurn))
    }

    async fn cancel(&self, _args: CancelNotification) -> Result<()> {
        Ok(())
    }
}

struct Broker {
    server: TlsTestServer,
    admin: KeyPair,
    agent: KeyPair,
    grants: AgentPermissions,
}

impl Broker {
    async fn start() -> Self {
        let admin = KeyPair::new_user();
        let agent = KeyPair::new_user();
        let prefix = AcpPrefix::new(PREFIX).unwrap();
        let session = AcpSessionId::new(SESSION).unwrap();
        let grants = AgentPermissions::for_assigned_session(&prefix, &session, INBOX_PREFIX).unwrap();
        let users = json!([
            {
                "nkey": admin.public_key(),
                "permissions": { "publish": [">"], "subscribe": [">"] }
            },
            {
                "nkey": agent.public_key(),
                "permissions": {
                    "publish": grants.publish_allow(),
                    "subscribe": grants.subscribe_allow(),
                }
            }
        ]);
        let configuration = format!("jetstream {{store_dir: \"/data\"}}\nauthorization {{users: {users}}}");
        let server = TlsTestServer::start_with_configuration(&configuration).await;
        Self {
            server,
            admin,
            agent,
            grants,
        }
    }

    async fn connect(&self, key: &KeyPair, inbox: Option<&str>) -> (async_nats::Client, Receiver<ServerError>) {
        let seed = NKeySeed::parse(&key.seed().unwrap()).unwrap();
        let (send, errors) = mpsc::channel(8);
        let mut options = self
            .server
            .connect_options(NatsAuth::NKey(seed))
            .await
            .expect("TLS setup")
            .event_callback(move |event| {
                let send = send.clone();
                async move {
                    if let async_nats::Event::ServerError(error) = event {
                        let _ = send.try_send(error);
                    }
                }
            });
        if let Some(inbox) = inbox {
            options = options.custom_inbox_prefix(inbox.to_owned());
        }
        let client = options.connect(self.server.address()).await.expect("connect");
        assert!(client.server_info().tls_required);
        (client, errors)
    }
}

async fn denied_publish(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    client
        .publish(subject.to_owned(), "probe".to_owned().into())
        .await
        .expect("local publish enqueue");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE, errors.recv())
        .await
        .expect("publish denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Publish to {subject:?}"))
    );
}

async fn denied_subscription(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    let _subscription = client.subscribe(subject.to_owned()).await.expect("local subscribe");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE, errors.recv())
        .await
        .expect("subscribe denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Subscription to {subject:?}"))
    );
}

async fn wait_for_commands_consumer(js: &jetstream::Context, prefix: &AcpPrefix) {
    let name = AcpStream::Commands.stream_name(prefix);
    tokio::time::timeout(WAIT, async {
        loop {
            let mut stream = js.get_stream(&name).await.expect("commands stream");
            if stream.info().await.expect("stream info").state.consumer_count > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("COMMANDS consumer");
}

#[tokio::test(flavor = "current_thread")]
async fn assigned_session_grants_serve_prompt_and_deny_wrong_prefix_and_kv() {
    let broker = Broker::start().await;
    let prefix = AcpPrefix::new(PREFIX).unwrap();
    let session = AcpSessionId::new(SESSION).unwrap();

    let (admin, _) = broker.connect(&broker.admin, None).await;
    let js = jetstream::new(admin.clone());
    provision_selected_streams(
        &NatsJetStreamClient::new(js.clone()),
        &prefix,
        [AcpStream::Commands, AcpStream::Responses, AcpStream::ClientOps],
    )
    .await
    .expect("provision assigned prefix streams");

    let (agent_nats, mut errors) = broker.connect(&broker.agent, Some(broker.grants.inbox_prefix())).await;
    let agent = PromptAgent::default();
    let answered = agent.answered.clone();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();

    let local = LocalSet::new();
    local
        .run_until(async move {
            let (_connection, serving) = AgentSideNatsConnection::with_jetstream_gated_until(
                agent,
                AdmitAll,
                agent_nats.clone(),
                NatsJetStreamClient::new(jetstream::new(agent_nats.clone())),
                prefix.clone(),
                |task| {
                    tokio::task::spawn_local(task);
                },
                async {
                    let _ = stopped.await;
                },
            );
            let serving = tokio::task::spawn_local(async move {
                serving.await.expect("agent serving");
            });
            wait_for_commands_consumer(&js, &prefix).await;

            let mut replies = admin.subscribe(ResponseSubject::new(&prefix, &session)).await.unwrap();
            admin.flush().await.unwrap();
            let req_id = ReqId::new();
            let encoded = encode_request(
                "session/prompt",
                RequestId::String(req_id.as_str().to_owned()),
                &PromptRequest::new(SESSION, vec![ContentBlock::from("assigned-session-prompt")]),
            )
            .unwrap();
            let mut headers = encoded.headers;
            headers.insert(SESSION_ID_HEADER, session.as_str());
            js.publish_with_headers(PromptSubject::new(&prefix, &session), headers, encoded.body)
                .await
                .unwrap()
                .await
                .unwrap();
            let reply = tokio::time::timeout(WAIT, replies.next())
                .await
                .expect("prompt reply")
                .expect("reply message");
            let headers = reply.headers.as_ref().expect("response headers");
            assert_eq!(
                acp_nats::wire::response_id_from_request_headers(headers),
                jsonrpc_nats::ResponseId::String(req_id.as_str().to_owned())
            );
            let response = acp_nats::wire::decode_response::<PromptResponse>(headers, &reply.payload)
                .expect("valid ACP reply")
                .expect("prompt must succeed under assigned grants");
            assert_eq!(response.stop_reason, StopReason::EndTurn);
            assert!(answered.load(Ordering::SeqCst), "handler must see the prompt");

            for subject in [
                client_ops::FsWriteTextFileSubject::new(&prefix, &session).to_string(),
                client_ops::TerminalCreateSubject::new(&prefix, &session).to_string(),
                client_ops::SessionRequestPermissionSubject::new(&prefix, &session).to_string(),
                ResponseSubject::new(&prefix, &AcpSessionId::new("session-other").unwrap()).to_string(),
                format!("$JS.API.CONSUMER.CREATE.{}", AcpStream::Commands.stream_name(&prefix)),
                format!(
                    "$JS.API.CONSUMER.DELETE.{}.AGENT_COMMANDS",
                    AcpStream::Commands.stream_name(&prefix)
                ),
            ] {
                denied_publish(&agent_nats, &mut errors, &subject).await;
            }
            denied_subscription(&agent_nats, &mut errors, "_INBOX.other.>").await;
            denied_publish(
                &agent_nats,
                &mut errors,
                &format!("{OTHER_PREFIX}.v1.session.{SESSION}.agent.response"),
            )
            .await;
            denied_subscription(&agent_nats, &mut errors, &format!("{OTHER_PREFIX}.v1.global.agent.>")).await;
            denied_publish(&agent_nats, &mut errors, "$KV.TEAM_SESSIONS.assigned-probe").await;
            denied_publish(&agent_nats, &mut errors, "$KV.TEAM_SESSION_ASSIGNMENTS.assigned-probe").await;

            let _ = stop.send(());
            tokio::time::timeout(WAIT, serving)
                .await
                .expect("serving stop")
                .expect("serving join");
        })
        .await;
}
