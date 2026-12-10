//! What a client's messages do while a prompt is still running, over the
//! whole NATS path: client JSON-RPC → bridge → COMMANDS → agent-side
//! connection → agent.
//!
//! The agent here answers a second prompt the way the harness does (v1:
//! "Prompt already in progress"). The path under test must deliver that
//! answer, deliver a steer and a cancel while the turn runs, and keep each
//! answer with its own request.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use acp_nats::boundary::{BoundaryExit, connect_agent_boundary};
use acp_nats::jetstream::provision::provision_streams;
use acp_nats::nats::{AcpStream, global};
use acp_nats::{AcpPrefix, AgentHandler, Bridge, Config, NatsConfig, NatsJetStreamClient};
use acp_nats_agent::AgentSideNatsConnection;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, ExtRequest, ExtResponse, InitializeRequest,
    InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, StopReason,
};
use agent_client_protocol::{Error, ErrorCode, Result};
use jsonrpc_nats::RequestId;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::sync::Notify;
use tokio::time::timeout;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::SystemClock;

const WAIT: Duration = Duration::from_secs(10);
const STEER: &str = "_libtrogonai/steer";

/// Runs one prompt at a time, like the harness. The running prompt ends when
/// the client cancels it.
#[derive(Default)]
struct OneTurnAtATime {
    running: AtomicBool,
    prompts: AtomicU64,
    started: Notify,
    cancelled: Notify,
    seen: Mutex<Vec<String>>,
}

#[derive(Clone)]
struct Agent(Arc<OneTurnAtATime>);

impl Agent {
    fn saw(&self, what: impl Into<String>) {
        self.0.seen.lock().unwrap().push(what.into());
    }
}

#[async_trait::async_trait]
impl AgentHandler for Agent {
    async fn initialize(&self, args: InitializeRequest) -> Result<InitializeResponse> {
        Ok(InitializeResponse::new(args.protocol_version))
    }

    async fn authenticate(&self, _args: AuthenticateRequest) -> Result<AuthenticateResponse> {
        Ok(AuthenticateResponse::new())
    }

    async fn new_session(&self, _args: NewSessionRequest) -> Result<NewSessionResponse> {
        Ok(NewSessionResponse::new("s1"))
    }

    async fn prompt(&self, _args: PromptRequest) -> Result<PromptResponse> {
        self.0.prompts.fetch_add(1, Ordering::SeqCst);
        if self.0.running.swap(true, Ordering::SeqCst) {
            self.saw("prompt refused");
            return Err(Error::new(ErrorCode::INVALID_REQUEST, "Prompt already in progress"));
        }
        self.saw("prompt started");
        self.0.started.notify_one();
        self.0.cancelled.notified().await;
        self.0.running.store(false, Ordering::SeqCst);
        Ok(PromptResponse::new(StopReason::Cancelled))
    }

    async fn cancel(&self, _args: CancelNotification) -> Result<()> {
        self.saw("cancel");
        self.0.cancelled.notify_one();
        Ok(())
    }

    async fn ext_method(&self, args: ExtRequest) -> Result<ExtResponse> {
        let running = self.0.running.load(Ordering::SeqCst);
        self.saw(format!("{} while running={running}", args.method));
        Ok(ExtResponse::new(
            serde_json::value::to_raw_value(&json!({ "accepted": true }))
                .unwrap()
                .into(),
        ))
    }
}

async fn send<W: AsyncWrite + Unpin>(writer: &mut W, frame: Value) {
    let mut bytes = serde_json::to_vec(&frame).unwrap();
    bytes.push(b'\n');
    writer.write_all(&bytes).await.unwrap();
}

/// The next frame that answers request `id`; notifications in between are skipped.
async fn answer_to<R: AsyncBufRead + Unpin>(lines: &mut Lines<R>, id: u64) -> Value {
    timeout(WAIT, async {
        loop {
            let line = lines.next_line().await.unwrap().expect("the client stream stays open");
            let frame: Value = serde_json::from_str(&line).unwrap();
            if frame["id"] == id && frame.get("method").is_none() {
                return frame;
            }
            assert!(
                frame.get("id").is_none() || frame.get("method").is_some(),
                "an answer to another request arrived first: {frame}"
            );
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no answer to request {id}"))
}

async fn wait_for_agent(nats: &async_nats::Client, prefix: &AcpPrefix) {
    let subject = global::InitializeSubject::new(prefix).to_string();
    let request = InitializeRequest::new(agent_client_protocol::schema::ProtocolVersion::V1);
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let encoded = acp_nats::wire::encode_request("initialize", RequestId::Number(0), &request).unwrap();
        if nats
            .request_with_headers(subject.clone(), encoded.headers, encoded.body)
            .await
            .is_ok()
        {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "agent never answered on NATS");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn messages_sent_during_a_running_prompt_are_answered_while_it_runs() {
    let server = JetStreamTestServer::start().await;
    let prefix = AcpPrefix::new("midrun").unwrap();
    let jetstream = server.jetstream().await;
    provision_streams(&NatsJetStreamClient::new(jetstream.clone()), &prefix)
        .await
        .expect("provision the ACP streams");
    let state = Arc::new(OneTurnAtATime::default());
    let agent = Agent(state.clone());

    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            let agent_nats = server.client().await;
            let (_conn, serve) = AgentSideNatsConnection::with_jetstream(
                agent,
                agent_nats,
                NatsJetStreamClient::new(jetstream.clone()),
                prefix.clone(),
                |fut| {
                    tokio::task::spawn_local(fut);
                },
            );
            tokio::task::spawn_local(serve);

            let bridge_nats = server.client().await;
            wait_for_agent(&bridge_nats, &prefix).await;
            let bridge = Arc::new(Bridge::new(
                bridge_nats,
                NatsJetStreamClient::new(jetstream.clone()),
                SystemClock,
                &opentelemetry::global::meter("mid-run-messages"),
                Config::new(prefix.clone(), NatsConfig::from_url(server.address())),
            ));

            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            let (client_read, mut w) = tokio::io::split(client_io);
            let (server_read, server_write) = tokio::io::split(server_io);
            let boundary = connect_agent_boundary(
                bridge,
                async_compat::Compat::new(server_write),
                async_compat::Compat::new(server_read),
                async move |_cx| std::future::pending::<Result<()>>().await,
            );

            let state = state.clone();
            let client = async move {
                let mut lines = BufReader::new(client_read).lines();
                send(
                    &mut w,
                    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1}}),
                )
                .await;
                answer_to(&mut lines, 1).await;
                send(
                    &mut w,
                    json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":"/tmp","mcpServers":[]}}),
                )
                .await;
                let created = answer_to(&mut lines, 2).await;
                assert_eq!(created["result"]["sessionId"], "s1", "{created}");

                let prompt = |id: u64, text: &str| {
                    json!({"jsonrpc":"2.0","id":id,"method":"session/prompt",
                           "params":{"sessionId":"s1","prompt":[{"type":"text","text":text}]}})
                };
                send(&mut w, prompt(3, "first")).await;
                timeout(WAIT, state.started.notified())
                    .await
                    .expect("the first prompt starts");

                // A second prompt is refused by the agent, and the client hears so now.
                send(&mut w, prompt(4, "second")).await;
                let refused = answer_to(&mut lines, 4).await;
                assert_eq!(refused["error"]["code"], -32600, "{refused}");

                // A steer reaches the agent while the turn runs.
                send(
                    &mut w,
                    json!({"jsonrpc":"2.0","id":5,"method":STEER,"params":{"sessionId":"s1","text":"left"}}),
                )
                .await;
                assert_eq!(answer_to(&mut lines, 5).await["result"], json!({"accepted": true}));

                // The cancel ends the first prompt, and its answer goes to request 3.
                send(
                    &mut w,
                    json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":"s1"}}),
                )
                .await;
                let first = answer_to(&mut lines, 3).await;
                assert_eq!(first["result"]["stopReason"], "cancelled", "{first}");
                drop(w);
            };

            let (outcome, ()) = tokio::join!(boundary, client);
            assert!(matches!(outcome, Ok(BoundaryExit::TransportClosed)), "{outcome:?}");
        })
        .await;

    assert_eq!(
        *state.seen.lock().unwrap(),
        vec![
            "prompt started".to_string(),
            "prompt refused".to_string(),
            format!("{STEER} while running=true"),
            "cancel".to_string(),
        ]
    );
    let mut commands = jetstream
        .get_stream(AcpStream::Commands.stream_name(&prefix))
        .await
        .unwrap();
    timeout(WAIT, async {
        while commands.info().await.unwrap().state.messages > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the refused prompt is consumed, not left for another host");
    assert_eq!(
        state.prompts.load(Ordering::SeqCst),
        2,
        "the refused prompt runs once, not again"
    );
}
