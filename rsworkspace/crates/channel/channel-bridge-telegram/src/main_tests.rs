use trogon_channel::ChannelStore;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::env::InMemoryEnv;
use trogon_std::log_capture::{CapturedEvents, CapturedLogs, LevelFilter, LogLevel};

use super::runtime;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::InitializeResponse;
use channel_acp_port::{BridgeSettings, DeadLetters, DeliveryLimit, RunError};
use channel_telegram::PLATFORM;
use futures::{StreamExt, stream};
use std::time::Duration;
use teloxide::Bot;
use trogon_nats::jetstream::{ClaimBucket, ClaimResolver, ClaimRetention, NatsObjectStore};

fn settings() -> BridgeSettings {
    let env = InMemoryEnv::new();
    env.set("TELEGRAM_BOT_TOKEN", "fixture-token");
    env.set("TELEGRAM_BOT_ACCOUNT", "fixturebot");
    env.set("CHANNEL_PREFIX", "runtimetest");
    let Ok(settings) = BridgeSettings::from_env(&env, &PLATFORM) else {
        panic!("bridge settings");
    };
    settings
}

struct RuntimeFixture {
    _server: JetStreamTestServer,
    nats: async_nats::Client,
    js: async_nats::jetstream::Context,
    store: ChannelStore,
    claims: ClaimResolver<NatsObjectStore>,
    dead_letters: DeadLetters,
    settings: BridgeSettings,
}

impl RuntimeFixture {
    async fn new() -> Self {
        let server = JetStreamTestServer::start().await;
        let nats = server.client().await;
        let js = async_nats::jetstream::new(nats.clone());
        let settings = settings();
        let store = ChannelStore::ensure(&js, &settings.channel_prefix).await.unwrap();
        let claims = ClaimResolver::new(
            NatsObjectStore::provision_claim_bucket(&js, ClaimBucket::default(), ClaimRetention::EventSourced)
                .await
                .unwrap(),
        );
        let dead_letters = DeadLetters::ensure(&js, &settings.channel_prefix, DeliveryLimit::Unlimited)
            .await
            .unwrap();
        Self {
            _server: server,
            nats,
            js,
            store,
            claims,
            dead_letters,
            settings,
        }
    }

    async fn accept_initialization(&self) -> tokio::task::JoinHandle<()> {
        self.answer_initialization(Answer::Accept).await
    }

    async fn answer_initialization(&self, answer: Answer) -> tokio::task::JoinHandle<()> {
        let subject = acp_nats::nats::global::InitializeSubject::new(self.settings.acp.acp_prefix_ref());
        let mut requests = self.nats.subscribe(subject.to_string()).await.unwrap();
        self.nats.flush().await.unwrap();
        let nats = self.nats.clone();
        tokio::spawn(async move {
            let request = tokio::time::timeout(Duration::from_secs(5), requests.next())
                .await
                .unwrap()
                .unwrap();
            let payload: serde_json::Value = serde_json::from_slice(&request.payload).unwrap();
            assert_eq!(payload["method"], "initialize");
            let id = acp_nats::wire::response_id_from_request_headers(&request.headers.unwrap_or_default());
            let response = match answer {
                Answer::Accept => {
                    acp_nats::wire::encode_success(id, &InitializeResponse::new(ProtocolVersion::V1)).unwrap()
                }
                Answer::Refuse => acp_nats::wire::encode_agent_error(
                    id,
                    &agent_client_protocol::Error::invalid_params().data("unsupported client"),
                ),
            };
            nats.publish_with_headers(request.reply.unwrap(), response.headers, response.body)
                .await
                .unwrap();
            nats.flush().await.unwrap();
        })
    }
}

#[tokio::test]
async fn runtime_fails_after_initializing_when_inbound_stream_ends() {
    let fixture = RuntimeFixture::new().await;
    let initialized = fixture.accept_initialization().await;
    tokio::task::LocalSet::new()
        .run_until(async move {
            let error = tokio::time::timeout(
                Duration::from_secs(5),
                runtime(&fixture.settings, Bot::new("fixture-token")).run(
                    fixture.nats,
                    &fixture.store,
                    &fixture.claims,
                    &fixture.dead_letters,
                    stream::empty(),
                    std::future::pending(),
                ),
            )
            .await
            .unwrap()
            .expect_err("a bridge that can no longer receive updates must fail");
            assert!(matches!(error, RunError::InboundEnded), "{error:?}");
            initialized.await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn runtime_honors_shutdown_while_inbound_stream_remains_open() {
    let fixture = RuntimeFixture::new().await;
    let initialized = fixture.accept_initialization().await;
    tokio::task::LocalSet::new()
        .run_until(async move {
            tokio::time::timeout(
                Duration::from_secs(5),
                runtime(&fixture.settings, Bot::new("fixture-token")).run(
                    fixture.nats,
                    &fixture.store,
                    &fixture.claims,
                    &fixture.dead_letters,
                    stream::pending(),
                    // Once the agent has answered, so the bridge is serving
                    // when it is told to stop.
                    async { initialized.await.unwrap() },
                ),
            )
            .await
            .unwrap()
            .unwrap();
        })
        .await;
}

#[tokio::test]
async fn runtime_continues_after_receive_and_message_processing_errors() {
    let logs = CapturedLogs::isolated();
    let events = CapturedEvents::new();
    let _capture = logs.is_none().then(|| events.install(LevelFilter::WARN));
    let fixture = RuntimeFixture::new().await;
    let initialized = fixture.accept_initialization().await;
    let updates = fixture
        .js
        .create_stream(async_nats::jetstream::stream::Config {
            name: "TELEGRAM_RUNTIME_RECOVERY".into(),
            subjects: vec!["telegram.update".into()],
            ..Default::default()
        })
        .await
        .unwrap();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(trogon_nats::jetstream::HEADER_CLAIM_CHECK, "v1");
    fixture
        .js
        .publish_with_headers("telegram.update", headers, "not-json".into())
        .await
        .unwrap()
        .await
        .unwrap();
    fixture
        .js
        .publish("telegram.update", "not-json".into())
        .await
        .unwrap()
        .await
        .unwrap();
    let consumer = updates
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            ack_policy: async_nats::jetstream::consumer::AckPolicy::Explicit,
            ..Default::default()
        })
        .await
        .unwrap();
    let mut deliveries = consumer.fetch().max_messages(2).messages().await.unwrap();
    let (unredeemable, invalid_message) = tokio::time::timeout(Duration::from_secs(5), async {
        let unredeemable = deliveries.next().await.unwrap().unwrap();
        let invalid_message = deliveries.next().await.unwrap().unwrap();
        (unredeemable, invalid_message)
    })
    .await
    .unwrap();
    assert_eq!(consumer.get_info().await.unwrap().num_ack_pending, 2);
    let messages = stream::iter([
        Err(async_nats::jetstream::consumer::pull::MessagesError::from(
            async_nats::jetstream::consumer::pull::MessagesErrorKind::MissingHeartbeat,
        )),
        Ok(unredeemable),
        Ok(invalid_message),
    ]);
    tokio::task::LocalSet::new()
        .run_until(async move {
            tokio::time::timeout(
                Duration::from_secs(5),
                runtime(&fixture.settings, Bot::new("fixture-token")).run(
                    fixture.nats,
                    &fixture.store,
                    &fixture.claims,
                    &fixture.dead_letters,
                    messages,
                    std::future::pending(),
                ),
            )
            .await
            .unwrap()
            .expect_err("the updates run out, which ends the bridge");
            initialized.await.unwrap();
        })
        .await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let info = consumer.get_info().await.unwrap();
            if info.num_ack_pending == 1 && info.num_pending == 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the unredeemable update remains pending while the malformed update is acknowledged");
    if let Some(logs) = logs {
        let records = logs.records();
        assert!(records.iter().any(|record| {
            record.level == LogLevel::Error
                && record
                    .message
                    .contains("Failed to process inbound message; leaving unacked for redelivery")
                && record.message.contains("MissingKey")
        }));
        assert!(records.iter().any(|record| {
            record.level == LogLevel::Warn && record.message.contains("Unparseable Telegram update; dropping")
        }));
        return;
    }
    let events = events.events();
    assert!(events.iter().any(|event| {
        event.message() == Some("Failed to process inbound message; leaving unacked for redelivery")
            && event.field("error").is_some_and(|error| error.contains("MissingKey"))
    }));
    assert!(
        events
            .iter()
            .any(|event| event.message() == Some("Unparseable Telegram update; dropping"))
    );
}

/// How the fixture agent answers `initialize`.
#[derive(Clone, Copy)]
enum Answer {
    Accept,
    Refuse,
}

/// A bridge and its agent start in no particular order. With no agent yet the
/// bridge waits rather than exiting into a restart loop, and once the agent
/// answers it goes on to serve: here, as far as its inbound stream ending.
#[tokio::test]
async fn runtime_waits_for_an_agent_that_is_not_there_yet() {
    let fixture = RuntimeFixture::new().await;
    tokio::task::LocalSet::new()
        .run_until(async move {
            let late_agent = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                fixture.accept_initialization().await.await.unwrap();
            };
            let bridge = runtime(&fixture.settings, Bot::new("fixture-token")).run(
                fixture.nats.clone(),
                &fixture.store,
                &fixture.claims,
                &fixture.dead_letters,
                stream::empty(),
                std::future::pending(),
            );
            let (result, ()) =
                tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(bridge, late_agent) })
                    .await
                    .expect("the bridge serves once the agent answers");
            let error = result.expect_err("the empty inbound stream ends the bridge");
            assert_eq!(error.to_string(), "inbound consumer stream ended");
        })
        .await;
}

/// Waiting for the agent is not a hang: a shutdown signal still ends the
/// bridge cleanly.
#[tokio::test]
async fn runtime_honors_shutdown_while_waiting_for_the_agent() {
    let fixture = RuntimeFixture::new().await;
    tokio::task::LocalSet::new()
        .run_until(async move {
            tokio::time::timeout(
                Duration::from_secs(5),
                runtime(&fixture.settings, Bot::new("fixture-token")).run(
                    fixture.nats,
                    &fixture.store,
                    &fixture.claims,
                    &fixture.dead_letters,
                    stream::pending(),
                    tokio::time::sleep(Duration::from_millis(300)),
                ),
            )
            .await
            .expect("shutdown ends the wait")
            .expect("a shutdown is a clean exit");
        })
        .await;
}

/// An agent that answers and refuses is not going to change its mind, so that
/// still fails the boot.
#[tokio::test]
async fn runtime_fails_when_the_agent_refuses_to_initialize() {
    let fixture = RuntimeFixture::new().await;
    let refused = fixture.answer_initialization(Answer::Refuse).await;
    let error = tokio::task::LocalSet::new()
        .run_until(async move {
            tokio::time::timeout(
                Duration::from_secs(5),
                runtime(&fixture.settings, Bot::new("fixture-token")).run(
                    fixture.nats,
                    &fixture.store,
                    &fixture.claims,
                    &fixture.dead_letters,
                    stream::pending(),
                    std::future::pending(),
                ),
            )
            .await
            .expect("a refusal is not waited out")
            .unwrap_err()
        })
        .await;
    refused.await.unwrap();
    assert!(matches!(error, RunError::Initialize(_)), "{error:?}");
}

#[tokio::test]
async fn runtime_fails_when_the_client_subscription_is_drained() {
    let fixture = RuntimeFixture::new().await;
    let initialized = fixture.accept_initialization().await;
    let client = fixture.nats.clone();
    let (consuming, ready) = tokio::sync::oneshot::channel();
    let mut consuming = Some(consuming);
    let messages = stream::poll_fn(move |_| {
        if let Some(consuming) = consuming.take() {
            consuming.send(()).unwrap();
        }
        std::task::Poll::Pending
    });
    tokio::task::LocalSet::new()
        .run_until(async move {
            let drain = async {
                initialized.await.unwrap();
                ready.await.unwrap();
                client.drain().await.unwrap();
            };
            let runtime = runtime(&fixture.settings, Bot::new("fixture-token")).run(
                fixture.nats,
                &fixture.store,
                &fixture.claims,
                &fixture.dead_letters,
                messages,
                std::future::pending(),
            );
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(runtime, drain) })
                .await
                .unwrap();
            let error = result.expect_err("a bridge that can no longer render replies must fail");
            assert!(matches!(error, RunError::ClientTaskEnded(_)), "{error:?}");
        })
        .await;
}
