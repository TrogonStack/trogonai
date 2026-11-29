//! The process around a [`Pipeline`]: binding the gateway's inbound stream and
//! claim bucket, starting the ACP client, and serving until shutdown. None of
//! it depends on the platform, so a bridge binary supplies only its decoder, its
//! outbound client and the settings it read, and a new platform does not start
//! by copying another bridge's `main`.

#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use acp_nats::AgentHandler as _;
use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::schema::{Implementation, InitializeRequest};
use async_nats::jetstream::consumer::pull;
use tracing::info;
use trogon_channel::{AgentId, ChannelAccount, ChannelStore};
use trogon_nats::jetstream::object_store::ProvisionObjectStoreError;
use trogon_nats::jetstream::{ClaimBucket, ClaimResolver, NatsObjectStore};
use trogon_std::UuidV7Generator;
use trogon_telemetry::ServiceName;

use crate::constants::INBOUND_PROGRESS_INTERVAL;
use crate::pipeline::{DecodeInbound, Pipeline, SendText, SendTyping, inbound_consumer_config};
use crate::{AcpBridge, AcpPort, BufferedRenderClient, SessionMethods};

/// Where a bridge's inbound messages come from. Everything here is the
/// gateway's to provision; the bridge only binds to it.
pub struct InboundSource<'a> {
    /// The stream the gateway source for this platform publishes to.
    pub stream: &'a str,
    /// The durable consumer's name, unique per bridge and environment.
    pub durable: String,
    /// Only the subject the bridge carries, when its stream holds more (the
    /// Discord stream carries every gateway event). The server filters, rather
    /// than the bridge acking and dropping the rest one by one.
    pub filter_subject: Option<String>,
    /// Where the gateway offloads bodies over the NATS max payload.
    pub claim_bucket: ClaimBucket,
}

/// A bound inbound source, ready for [`BridgeRuntime::run`].
pub struct Inbound {
    pub claims: ClaimResolver<NatsObjectStore>,
    pub messages: pull::Stream,
}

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
    #[error("failed to open inbound messages")]
    Messages(#[source] async_nats::jetstream::consumer::StreamError),
}

/// Bind the stream, the claim bucket and the durable consumer the pipeline
/// reads from.
///
/// The claim bucket has the same owner as the stream: the gateway creates it at
/// startup and sizes its retention against the longest-retained stream it
/// serves. Refusing to start without it turns a missing gateway into a boot
/// failure, rather than into an oversized message that arrives one day and
/// cannot be redeemed.
pub async fn open_inbound(
    js: &async_nats::jetstream::Context,
    source: InboundSource<'_>,
) -> Result<Inbound, BootError> {
    let stream = js
        .get_stream(source.stream)
        .await
        .map_err(|source_error| BootError::StreamMissing {
            stream: source.stream.to_string(),
            source: source_error,
        })?;
    let bucket = source.claim_bucket.to_string();
    let claims = ClaimResolver::new(
        NatsObjectStore::bind_claim_bucket(js, source.claim_bucket)
            .await
            .map_err(|source| BootError::ClaimBucketMissing { bucket, source })?,
    );
    let config = pull::Config {
        filter_subject: source.filter_subject.unwrap_or_default(),
        ..inbound_consumer_config(source.durable.clone())
    };
    let consumer = stream
        .get_or_create_consumer(&source.durable, config)
        .await
        .map_err(BootError::Consumer)?;
    let messages = consumer.messages().await.map_err(BootError::Messages)?;
    Ok(Inbound { claims, messages })
}

/// Why a running bridge stopped serving. Only shutdown is a clean exit; each of
/// these leaves the bridge unable to serve, so it fails the process for its
/// supervisor to restart.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("ACP initialize failed: {0}")]
    Initialize(agent_client_protocol::Error),
    #[error("ACP client task ended; agent responses can no longer be rendered: {0}")]
    ClientTaskEnded(String),
    #[error("inbound consumer stream ended")]
    InboundEnded,
}

/// Everything a bridge's serving loop needs, platform halves included.
pub struct BridgeRuntime<'a, D, O> {
    /// Names the bridge's metrics.
    pub service: ServiceName,
    /// How the agent tells this bridge from another client sharing its prefix,
    /// which an acp-host refuses.
    pub client_info: Implementation,
    pub acp: acp_nats::Config,
    pub agent_cwd: PathBuf,
    pub store: &'a ChannelStore,
    pub claims: &'a ClaimResolver<NatsObjectStore>,
    pub account: &'a ChannelAccount,
    pub agent_id: &'a AgentId,
    pub inbound: D,
    pub outbound: O,
}

impl<D, O> BridgeRuntime<'_, D, O>
where
    D: DecodeInbound,
    O: SendTyping<D::ReplyTo> + SendText<D::ReplyTo>,
{
    /// Start the ACP client, initialize the agent, and consume until
    /// `shutdown` resolves. Must run inside a `LocalSet`: the client task is
    /// spawned locally because the ACP connection is not `Send`.
    pub async fn run<M, S>(self, nats: async_nats::Client, messages: M, shutdown: S) -> Result<(), RunError>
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
            self.acp,
        ));
        let renderer = Arc::new(BufferedRenderClient::new());

        let mut client_task =
            tokio::task::spawn_local(acp_nats::client::run(nats.clone(), renderer.clone(), bridge.clone()));
        let initialized = bridge
            .initialize(InitializeRequest::new(ProtocolVersion::LATEST).client_info(self.client_info))
            .await
            .map_err(RunError::Initialize)?;
        let session_methods = SessionMethods::advertised(&initialized);
        info!(
            protocol = %initialized.protocol_version,
            session_methods = %session_methods,
            "ACP agent initialized; consuming inbound messages"
        );

        let port = AcpPort::new(bridge.clone(), self.agent_cwd, session_methods);
        let pipeline = Pipeline {
            store: self.store,
            port: &port,
            renderer: renderer.as_ref(),
            inbound: &self.inbound,
            outbound: &self.outbound,
            claims: self.claims,
            account: self.account,
            agent_id: self.agent_id,
            ids: &UuidV7Generator,
        };

        let outcome = tokio::select! {
            () = shutdown => {
                info!("Shutting down");
                Ok(())
            }
            result = &mut client_task => Err(RunError::ClientTaskEnded(format!("{result:?}"))),
            () = pipeline.consume(messages, INBOUND_PROGRESS_INTERVAL) => Err(RunError::InboundEnded),
        };

        client_task.abort();
        outcome
    }
}
