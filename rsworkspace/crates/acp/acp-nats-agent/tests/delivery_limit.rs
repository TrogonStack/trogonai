//! A command that never settles (its host stops or crashes on it every time)
//! runs a bounded number of times. The delivery after the last run is
//! answered with an error and removed, instead of going to the next host.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use acp_nats::jetstream::consumers::COMMANDS_MAX_RUNS;
use acp_nats::jetstream::provision::provision_selected_streams;
use acp_nats::nats::AcpStream;
use acp_nats::wire::encode_request;
use acp_nats::{AcpPrefix, AgentHandler};
use acp_nats_agent::{AdmitAll, AgentSideNatsConnection};
use agent_client_protocol::Result;
use agent_client_protocol::v1::schema::{
    AuthenticateRequest, AuthenticateResponse, CancelNotification, InitializeRequest, InitializeResponse,
    LoadSessionRequest, LoadSessionResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
    StopReason,
};
use async_nats::jetstream::stream::Stream;
use futures::StreamExt;
use jsonrpc_nats::RequestId;
use tokio::sync::Notify;
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_nats::test_support::JetStreamTestServer;

const PROMPTLY: Duration = Duration::from_secs(5);

/// Starts on `session/load` and never finishes, like a command that takes
/// its host down every time it runs.
#[derive(Clone, Default)]
struct NeverSettles {
    runs: Arc<AtomicU64>,
    started: Arc<Notify>,
}

#[async_trait::async_trait]
impl AgentHandler for NeverSettles {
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
        Ok(PromptResponse::new(StopReason::EndTurn))
    }

    async fn cancel(&self, _args: CancelNotification) -> Result<()> {
        Ok(())
    }

    async fn load_session(&self, _args: LoadSessionRequest) -> Result<LoadSessionResponse> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        self.started.notify_one();
        std::future::pending().await
    }
}

async fn wait_for_commands_consumer(stream: &mut Stream) {
    tokio::time::timeout(PROMPTLY, async {
        while stream.info().await.unwrap().state.consumer_count == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the agent side creates its COMMANDS consumer");
}

/// Serves COMMANDS until `until` resolves, then stops the host, which hands
/// back whatever it holds.
async fn serve_one_host<A: AgentHandler + Sync + Clone + 'static>(
    agent: A,
    nats: &async_nats::Client,
    js: &NatsJetStreamClient,
    prefix: &AcpPrefix,
    until: impl std::future::Future<Output = ()>,
) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let (_connection, serving) = AgentSideNatsConnection::with_jetstream_gated_until(
        agent,
        AdmitAll,
        nats.clone(),
        js.clone(),
        prefix.clone(),
        |task| {
            tokio::task::spawn_local(task);
        },
        async move {
            let _ = stopped.await;
        },
    );
    let serving = tokio::task::spawn_local(serving);
    until.await;
    let _ = stop.send(());
    tokio::time::timeout(PROMPTLY, serving)
        .await
        .expect("serving settles its commands and returns")
        .unwrap()
        .expect("serving ends cleanly");
}

#[tokio::test(flavor = "current_thread")]
async fn a_command_that_never_settles_is_answered_with_an_error_after_its_last_run() {
    let server = JetStreamTestServer::start().await;
    let nats = server.client().await;
    let jetstream = async_nats::jetstream::new(nats.clone());
    let js = NatsJetStreamClient::new(jetstream.clone());
    let prefix = AcpPrefix::new("poison").unwrap();
    provision_selected_streams(&js, &prefix, [AcpStream::Commands, AcpStream::Responses])
        .await
        .expect("provision COMMANDS and RESPONSES");
    let mut stream = jetstream
        .get_stream(AcpStream::Commands.stream_name(&prefix))
        .await
        .unwrap();
    let mut responses = nats.subscribe("poison.v1.session.s1.agent.response").await.unwrap();

    let agent = NeverSettles::default();
    let local = tokio::task::LocalSet::new();
    local
        .run_until(async {
            // Each run ends with its host stopping, which hands the command
            // back for the next host.
            for run in 1..=COMMANDS_MAX_RUNS {
                serve_one_host(agent.clone(), &nats, &js, &prefix, async {
                    if run == 1 {
                        wait_for_commands_consumer(&mut stream).await;
                        let command = encode_request(
                            "session/load",
                            RequestId::String("load-1".into()),
                            &LoadSessionRequest::new("s1", "/tmp"),
                        )
                        .unwrap();
                        jetstream
                            .publish_with_headers("poison.v1.session.s1.agent.load", command.headers, command.body)
                            .await
                            .unwrap()
                            .await
                            .expect("COMMANDS stores the command");
                    }
                    tokio::time::timeout(PROMPTLY, agent.started.notified())
                        .await
                        .expect("each run starts on the command");
                })
                .await;
            }

            // The next host gets the command once more and answers it with an
            // error instead of running it.
            serve_one_host(agent.clone(), &nats, &js, &prefix, async {
                let answer = tokio::time::timeout(PROMPTLY, responses.next())
                    .await
                    .expect("the client gets an answer")
                    .expect("a response");
                let body: serde_json::Value = serde_json::from_slice(&answer.payload).unwrap();
                assert_eq!(body["id"], "load-1", "{body}");
                assert!(body.get("error").is_some(), "an error, not a result: {body}");
            })
            .await;
        })
        .await;

    assert_eq!(agent.runs.load(Ordering::SeqCst), COMMANDS_MAX_RUNS);
    let left = stream.info().await.unwrap().state.messages;
    assert_eq!(left, 0, "the command is removed, not left for the next host");
}
