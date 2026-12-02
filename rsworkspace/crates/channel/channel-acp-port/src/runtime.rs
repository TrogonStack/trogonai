//! The process around a [`Pipeline`]: connecting, seeding, binding the
//! gateway's inbound stream and claim bucket, starting the ACP client and
//! serving until shutdown. None of it depends on the platform, so a bridge
//! binary is its [`Platform`](crate::Platform), its decoder and its outbound
//! sender, and a new platform does not start by copying another bridge's
//! `main`.

#[cfg(test)]
mod tests;

use std::sync::Arc;

use acp_nats::AgentHandler as _;
use acp_nats::boundary::AbortOnDrop;
use agent_client_protocol::ErrorCode;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{Implementation, InitializeRequest};
use async_nats::jetstream::consumer::pull;
use futures::StreamExt as _;
use tracing::{info, warn};
use trogon_channel::store::PrincipalRecord;
use trogon_channel::{ChannelStore, ChannelStoreError, EndpointError, PrincipalId, ensure_media_objects};
use trogon_nats::jetstream::object_store::ProvisionObjectStoreError;
use trogon_nats::jetstream::{ClaimResolver, NatsObjectStore};
use trogon_std::UuidV7Generator;
use trogon_std::signal::shutdown_signal;
use trogon_telemetry::ServiceName;

use crate::constants::{INBOUND_PROGRESS_INTERVAL, INITIALIZE_BACKOFF_MAX, INITIALIZE_BACKOFF_START};
use crate::dead_letters::{DeadLetters, EnsureDeadLettersError};
use crate::delivery_limit::DeliveryLimit;
use crate::idle_threads::forget_idle_threads;
use crate::outbound::{EditText, SendTyping};
use crate::pipeline::{DecodeInbound, Pipeline, inbound_consumer_config};
use crate::settings::BridgeSettings;
use crate::{AcpBridge, AcpPort, BufferedRenderClient, SessionMethods};

/// Why a bridge could not bind its inbound source. Every variant is a boot
/// failure on purpose: each names something the gateway owns, and a bridge that
/// started without it would look healthy while unable to answer.
#[derive(Debug, thiserror::Error)]
pub enum BootError {
    #[error("inbound stream '{stream}' not found; the trogon-gateway source must provision it")]
    StreamMissing {
        stream: String,
        #[source]
        source: async_nats::jetstream::context::GetStreamError,
    },
    #[error("claim bucket '{bucket}' not found; the trogon-gateway must provision it")]
    ClaimBucketMissing {
        bucket: String,
        #[source]
        source: ProvisionObjectStoreError,
    },
    #[error("failed to create inbound consumer")]
    Consumer(#[source] async_nats::jetstream::stream::ConsumerError),
    #[error("failed to update the inbound consumer's subject filters")]
    UpdateConsumer(#[source] async_nats::jetstream::stream::ConsumerUpdateError),
    #[error("failed to open inbound messages")]
    Messages(#[source] async_nats::jetstream::consumer::StreamError),
}

/// Why the configured principals could not be seeded.
#[derive(Debug, thiserror::Error)]
pub enum SeedError {
    #[error("seeded user {user} does not make a usable principal id")]
    Principal {
        user: String,
        #[source]
        source: EndpointError,
    },
    #[error("failed to link a seeded principal")]
    Store(#[from] ChannelStoreError),
}

/// Why a running bridge stopped serving. Only shutdown is a clean exit; each of
/// these leaves the bridge unable to serve, so it fails the process for its
/// supervisor to restart.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("ACP initialize failed: {0}")]
    Initialize(agent_client_protocol::Error),
    #[error("ACP client task ended; agent responses can no longer be rendered")]
    ClientTaskEnded(#[source] Option<tokio::task::JoinError>),
    #[error("inbound consumer stream ended")]
    InboundEnded,
    #[error("failed to subscribe to the requests the bridge acknowledges")]
    Acknowledge(#[source] async_nats::SubscribeError),
}

/// The subjects a consumer reads, however its config spells them: JetStream
/// takes one filter in `filter_subject` or several in `filter_subjects`.
fn filters(single: &str, several: &[String]) -> Vec<String> {
    let mut filters: Vec<String> = several.to_vec();
    if !single.is_empty() {
        filters.push(single.to_string());
    }
    filters.sort_unstable();
    filters
}

/// Answer every request on `requests` at once with an empty reply.
async fn acknowledge(nats: async_nats::Client, mut requests: async_nats::Subscriber) {
    while let Some(request) = requests.next().await {
        if let Some(reply) = request.reply
            && let Err(e) = nats.publish(reply, Default::default()).await
        {
            tracing::warn!(error = %e, subject = %request.subject, "Failed to acknowledge a request");
        }
    }
}

/// Why a bridge stopped, from boot to shutdown.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error("failed to connect to NATS")]
    Connect(#[from] trogon_nats::ConnectError),
    #[error("failed to open the channel store")]
    Store(#[from] ChannelStoreError),
    #[error(transparent)]
    DeadLetters(#[from] EnsureDeadLettersError),
    #[error(transparent)]
    Seed(#[from] SeedError),
    #[error("failed to provision the store the media tool reads files from")]
    MediaObjects(#[source] ProvisionObjectStoreError),
    #[error(transparent)]
    Boot(#[from] BootError),
    #[error(transparent)]
    Run(#[from] RunError),
}

/// Link every configured user to a principal named after the platform and the
/// user, by the user's own endpoint, which is also their direct messages with
/// the bot. Idempotent, so every boot seeds again.
pub async fn seed_principals(store: &ChannelStore, settings: &BridgeSettings) -> Result<(), SeedError> {
    for user in &settings.seed_users {
        let principal = PrincipalId::new(format!("{}-{user}", settings.account.channel())).map_err(|source| {
            SeedError::Principal {
                user: user.to_string(),
                source,
            }
        })?;
        let endpoint = settings.account.endpoint_for(user);
        store
            .link_endpoint(&principal, &PrincipalRecord::default(), &endpoint)
            .await?;
        info!(principal = %principal, endpoint = %endpoint, "Seeded principal");
    }
    Ok(())
}

/// A bound inbound source: the claims its oversized messages are redeemed from
/// and the messages themselves.
pub struct Inbound {
    pub claims: ClaimResolver<NatsObjectStore>,
    pub messages: pull::Stream,
    /// The consumer's own delivery limit, which may predate this build's
    /// configuration: an existing durable keeps the settings it was created
    /// with.
    pub limit: DeliveryLimit,
}

/// Bind the stream, the claim bucket and the durable consumer the pipeline
/// reads from. The durable is named `{durable}-{channel_prefix}`, so one stream
/// serves every environment.
///
/// The claim bucket has the same owner as the stream: the gateway creates it at
/// startup and sizes its retention against the longest-retained stream it
/// serves. Refusing to start without it turns a missing gateway into a boot
/// failure, rather than into an oversized message that arrives one day and
/// cannot be redeemed.
pub async fn open_inbound(
    js: &async_nats::jetstream::Context,
    settings: &BridgeSettings,
    durable: &str,
    filter_subjects: &[String],
) -> Result<Inbound, BootError> {
    let stream = js
        .get_stream(&settings.inbound_stream)
        .await
        .map_err(|source| BootError::StreamMissing {
            stream: settings.inbound_stream.clone(),
            source,
        })?;
    let claims = ClaimResolver::new(
        NatsObjectStore::bind_claim_bucket(js, settings.claim_bucket.clone())
            .await
            .map_err(|source| BootError::ClaimBucketMissing {
                bucket: settings.claim_bucket.to_string(),
                source,
            })?,
    );
    let durable = format!("{durable}-{}", settings.channel_prefix);
    let config = pull::Config {
        filter_subjects: filter_subjects.to_vec(),
        ..inbound_consumer_config(durable.clone())
    };
    let mut consumer: async_nats::jetstream::consumer::PullConsumer = stream
        .get_or_create_consumer(&durable, config.clone())
        .await
        .map_err(BootError::Consumer)?;
    // A durable that exists keeps the filters it was created with, and this
    // build may read more subjects (Slack slash commands); without this, the
    // new subjects would be acknowledged to the platform and never read. An
    // update keeps the durable's place in the stream.
    let wanted = filters(&config.filter_subject, &config.filter_subjects);
    let current = &consumer.cached_info().config;
    if filters(&current.filter_subject, &current.filter_subjects) != wanted {
        info!(durable = %durable, filters = ?wanted, "Updating the inbound consumer's subject filters");
        consumer = stream
            .update_consumer(config)
            .await
            .map_err(BootError::UpdateConsumer)?;
    }
    let limit = DeliveryLimit::from_max_deliver(consumer.cached_info().config.max_deliver);
    let messages = consumer.messages().await.map_err(BootError::Messages)?;
    Ok(Inbound {
        claims,
        messages,
        limit,
    })
}

/// One bridge: the shared settings plus what is its platform's own.
pub struct BridgeRuntime<'a, D, O> {
    pub settings: &'a BridgeSettings,
    /// Names the bridge's metrics.
    pub service: ServiceName,
    /// How the agent tells this bridge from another client sharing its prefix,
    /// which an acp-host refuses.
    pub client_info: Implementation,
    /// Durable consumer identity on the inbound stream. JetStream keys the ack
    /// floor by this string, so it is deployment state rather than a build
    /// artifact name: a literal means a crate rename cannot silently strand
    /// every deployment's position in the stream.
    pub durable: &'static str,
    /// Only the subjects the bridge carries, when its stream holds more (the
    /// Discord stream carries every gateway event). The server filters, rather
    /// than the bridge acking and dropping the rest one by one. Empty reads the
    /// whole stream.
    pub filter_subjects: &'a [String],
    /// Core NATS requests the gateway sends while a platform waits for an
    /// immediate answer (a Slack slash command must be acknowledged within
    /// three seconds), answered at once and empty. The message itself is on
    /// the stream and is answered there, like any other; this only keeps the
    /// platform from reporting a failure meanwhile.
    pub acknowledge: Option<&'a str>,
    pub inbound: D,
    pub outbound: O,
}

impl<D, O> BridgeRuntime<'_, D, O>
where
    D: DecodeInbound,
    O: SendTyping<D::ReplyTo> + EditText<D::ReplyTo>,
{
    /// Boot and serve until a shutdown signal.
    pub async fn serve(self) -> Result<(), ServeError> {
        let settings = self.settings;
        let nats = acp_nats::nats::connect(settings.acp.nats(), settings.nats_connect_timeout).await?;
        let js = async_nats::jetstream::new(nats.clone());
        let store = ChannelStore::ensure(&js, &settings.channel_prefix).await?;
        seed_principals(&store, settings).await?;
        if settings.media_tool.is_some() {
            // The tool only opens it, and may be launched before any downloader
            // has run to create it.
            ensure_media_objects(&js, &settings.channel_prefix)
                .await
                .map_err(ServeError::MediaObjects)?;
        }
        let Inbound {
            claims,
            messages,
            limit,
        } = open_inbound(&js, settings, self.durable, self.filter_subjects).await?;
        let dead_letters = DeadLetters::ensure(&js, &settings.channel_prefix, limit).await?;

        // The ACP connection is not `Send`, so its client task runs on this
        // thread.
        tokio::task::LocalSet::new()
            .run_until(self.run(nats, &store, &claims, &dead_letters, messages, shutdown_signal()))
            .await?;
        Ok(())
    }

    /// Start the ACP client, initialize the agent, and consume until
    /// `shutdown` resolves.
    ///
    /// An agent that is not there yet is waited for: a bridge and its agent
    /// start in no particular order, and exiting would only trade a wait for a
    /// restart loop. Only an agent that answers and refuses fails the boot.
    /// A shutdown is honoured throughout, mid-request included.
    ///
    /// Must run inside a `LocalSet`; [`serve`] provides one.
    ///
    /// [`serve`]: BridgeRuntime::serve
    pub async fn run<M, S>(
        self,
        nats: async_nats::Client,
        store: &ChannelStore,
        claims: &ClaimResolver<NatsObjectStore>,
        dead_letters: &DeadLetters,
        messages: M,
        shutdown: S,
    ) -> Result<(), RunError>
    where
        M: futures::Stream<Item = Result<async_nats::jetstream::Message, pull::MessagesError>> + Unpin,
        S: std::future::Future<Output = ()>,
    {
        let meter = trogon_telemetry::meter(self.service.as_str());
        let js_client = trogon_nats::jetstream::NatsJetStreamClient::new(async_nats::jetstream::new(nats.clone()));
        let bridge: Arc<AcpBridge> = Arc::new(acp_nats::Bridge::new(
            nats.clone(),
            js_client,
            trogon_std::time::SystemClock,
            &meter,
            self.settings.acp.clone(),
        ));
        let renderer = Arc::new(BufferedRenderClient::new());

        // Answered from the start, before the agent is even initialized: the
        // platform's deadline does not wait for it.
        // A queue group, so replicas sharing the durable answer each request
        // once between them rather than once each.
        let requests = match self.acknowledge {
            Some(subject) => Some(
                nats.queue_subscribe(subject.to_string(), self.durable.to_string())
                    .await
                    .map_err(RunError::Acknowledge)?,
            ),
            None => None,
        };
        let _acknowledging =
            requests.map(|requests| AbortOnDrop::new(tokio::task::spawn_local(acknowledge(nats.clone(), requests))));

        // Tied to this future on every way out, a failed initialize included.
        let mut client_task = AbortOnDrop::new(tokio::task::spawn_local(acp_nats::client::run(
            nats,
            renderer.clone(),
            bridge.clone(),
        )));
        let serve = async {
            let initialized = self.initialize(&bridge).await?;
            let session_methods = SessionMethods::advertised(&initialized);
            info!(
                protocol = %initialized.protocol_version,
                session_methods = %session_methods,
                "ACP agent initialized; consuming inbound messages"
            );

            let tools = self
                .settings
                .media_tool
                .iter()
                .map(|tool| tool.server(&self.settings.channel_prefix, &self.settings.account))
                .collect();
            let port = AcpPort::new(bridge.clone(), self.settings.agent_cwd.clone(), session_methods, tools);
            let pipeline = Pipeline {
                store,
                port: &port,
                renderer: renderer.as_ref(),
                inbound: &self.inbound,
                outbound: &self.outbound,
                claims,
                account: &self.settings.account,
                agent_id: &self.settings.agent_id,
                ids: &UuidV7Generator,
                group_admission: self.settings.group_admission,
            };
            let consume = pipeline.consume(
                messages,
                INBOUND_PROGRESS_INTERVAL,
                self.settings.turn_limit,
                dead_letters,
            );
            let forget = forget_idle_threads(store, &port, renderer.as_ref(), self.settings.thread_idle);
            tokio::select! {
                () = consume => Err(RunError::InboundEnded),
                never = forget => match never {},
            }
        };

        // One place says how a bridge ends, whether it is still waiting for its
        // agent or already serving.
        tokio::select! {
            () = shutdown => {
                info!("Shutting down");
                Ok(())
            }
            result = client_task.handle_mut() => Err(RunError::ClientTaskEnded(result.err())),
            outcome = serve => outcome,
        }
    }

    /// Initialize the agent, waiting for one that is not there yet: no
    /// responder or a timeout, which acp-nats reports, like an acp-host whose
    /// child is still starting, as [`acp_nats::AGENT_UNAVAILABLE`]. Asked
    /// again with a backoff up to [`INITIALIZE_BACKOFF_MAX`]; any other answer
    /// is the agent's, and final.
    async fn initialize(
        &self,
        bridge: &AcpBridge,
    ) -> Result<agent_client_protocol::v1::schema::InitializeResponse, RunError> {
        let request = InitializeRequest::new(ProtocolVersion::V1).client_info(self.client_info.clone());
        let mut backoff = INITIALIZE_BACKOFF_START;
        loop {
            match bridge.initialize(request.clone()).await {
                Ok(initialized) => return Ok(initialized),
                Err(error) if error.code == ErrorCode::new(acp_nats::AGENT_UNAVAILABLE) => {
                    warn!(error = %error, retry_in = ?backoff, "ACP agent unavailable; waiting for it");
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(INITIALIZE_BACKOFF_MAX);
                }
                Err(error) => return Err(RunError::Initialize(error)),
            }
        }
    }
}
