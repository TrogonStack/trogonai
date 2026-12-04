//! Real-server coverage for `session/update` across a NATS restart.
//!
//! The agent side stores each update in `CLIENT_OPS` and the client bridge
//! reads that stream, so a server that restarts mid-turn must still hand the
//! client every update once, in the order the agent sent them. Only a real
//! JetStream server that keeps its store across the restart shows that.

use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use acp_nats::client_handler::ClientHandler;
use acp_nats::jetstream::provision::provision_selected_streams;
use acp_nats::nats::AcpStream;
use acp_nats::{AcpPrefix, AcpSessionId, Bridge, Config, NatsClientProxy, NatsConfig, NatsJetStreamClient};
use agent_client_protocol::v1::schema::{
    ContentBlock, ContentChunk, RequestPermissionRequest, RequestPermissionResponse, SessionNotification,
    SessionUpdate,
};
use trogon_nats::test_support::RestartableTestServer;
use trogon_std::time::SystemClock;

type TestResult = Result<(), Box<dyn Error + Send + Sync>>;

const PREFIX: &str = "restart_updates";
const SESSION: &str = "session-1";
const UPDATES: usize = 60;

/// Connects with a fixed `reconnect_delay` between tries once the server is gone.
async fn connect(
    server: &RestartableTestServer,
    reconnect_delay: Duration,
) -> Result<async_nats::Client, async_nats::ConnectError> {
    async_nats::ConnectOptions::new()
        .reconnect_delay_callback(move |_| reconnect_delay)
        .connect(server.address())
        .await
}

/// Records the text of each chunk the client is handed, in order.
#[derive(Default)]
struct Transcript(Mutex<Vec<String>>);

impl Transcript {
    fn chunks(&self) -> Vec<String> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    async fn wait_for(&self, count: usize) -> Result<Vec<String>, String> {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let chunks = self.chunks();
                if chunks.len() >= count {
                    return chunks;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| format!("{count} chunks reach the client; got {:?}", self.chunks()))
    }
}

#[async_trait::async_trait]
impl ClientHandler for Transcript {
    async fn session_notification(&self, n: SessionNotification) -> agent_client_protocol::Result<()> {
        if let SessionUpdate::AgentMessageChunk(ContentChunk {
            content: ContentBlock::Text(text),
            ..
        }) = n.update
        {
            self.0.lock().unwrap_or_else(PoisonError::into_inner).push(text.text);
        }
        Ok(())
    }

    async fn request_permission(&self, _: RequestPermissionRequest) -> agent_client_protocol::Result<RequestPermissionResponse> {
        Err(agent_client_protocol::Error::method_not_found())
    }
}

fn chunk(text: impl Into<String>) -> SessionNotification {
    SessionNotification::new(
        SESSION,
        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::from(text.into()))),
    )
}

#[tokio::test]
async fn a_nats_restart_mid_turn_delivers_every_update_once_and_in_order() -> TestResult {
    let server = RestartableTestServer::start_with_jetstream().await;
    let prefix = AcpPrefix::new(PREFIX)?;
    let agent_nats = connect(&server, Duration::from_millis(100)).await?;
    let agent_js = NatsJetStreamClient::new(async_nats::jetstream::new(agent_nats.clone()));
    provision_selected_streams(&agent_js, &prefix, [AcpStream::ClientOps]).await?;

    // The bridge comes back well after the agent, so the agent sends updates
    // while nothing is subscribed to them on core NATS.
    let bridge_nats = connect(&server, Duration::from_millis(1500)).await?;
    let bridge = Arc::new(Bridge::new(
        bridge_nats.clone(),
        NatsJetStreamClient::new(async_nats::jetstream::new(bridge_nats.clone())),
        SystemClock,
        &opentelemetry::global::meter("acp-nats-restart-updates"),
        Config::new(prefix.clone(), NatsConfig::from_url(server.address())),
    ));
    let transcript = Arc::new(Transcript::default());
    let reading = tokio::spawn(acp_nats::client::run(bridge_nats, transcript.clone(), bridge));

    // The agent's side of the session, which keeps trying an update until the
    // stream has stored it.
    let agent = NatsClientProxy::new(
        agent_nats,
        AcpSessionId::new(SESSION)?,
        prefix,
        Duration::from_secs(60),
    );
    // The feed reads what is stored after it starts, so "ready" is sent until
    // one copy arrives; that is the point the feed is known to be reading.
    tokio::time::timeout(Duration::from_secs(30), async {
        while transcript.chunks().is_empty() {
            agent.session_notification(chunk("ready")).await?;
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok::<(), agent_client_protocol::Error>(())
    })
    .await??;
    let readies = transcript.chunks().len();

    let sending = tokio::spawn(async move {
        for index in 0..UPDATES {
            agent.session_notification(chunk(index.to_string())).await?;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<(), agent_client_protocol::Error>(())
    });

    transcript.wait_for(readies + UPDATES / 3).await?;
    server.stop().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    server.restart().await;

    tokio::time::timeout(Duration::from_secs(90), sending).await???;
    let received = transcript.wait_for(readies + UPDATES).await?;
    // Anything sent twice would arrive after the last one; give it the chance.
    tokio::time::sleep(Duration::from_millis(500)).await;
    reading.abort();

    let expected: Vec<String> = std::iter::repeat_n("ready".to_owned(), readies)
        .chain((0..UPDATES).map(|index| index.to_string()))
        .collect();
    assert_eq!(received, expected);
    assert_eq!(transcript.chunks(), expected, "no update was delivered twice");
    Ok(())
}
