//! Composition root for the adapter.

use std::future::Future;
use std::sync::Arc;

use grpc_nats_micro::ServeError;
use tokio::sync::watch;
use tokio::time::{sleep, timeout};
use trogon_nats::jetstream::NatsJetStreamClient;
use trogon_nats::{ConnectError, NatsAuth, NatsTls};
use trogon_std::time::SystemClock;
use trogonai_proto::rex::v1::Principal;

use crate::authorizer::{Authorizer, DefaultAuthorizer};
use crate::config::Settings;
use crate::constants::{
    HEARTBEAT_INTERVAL, JETSTREAM_ACK_TIMEOUT, NATS_CONNECT_TIMEOUT, REBUILD_RETRY_INITIAL, REBUILD_RETRY_MAX,
    REX_API_REVISION, REX_MIN_API_REVISION,
};
use crate::event_sink::{JetStreamEventSink, StreamValidationError, validate_event_stream};
use crate::events::{EventContext, EventNormalizer};
use crate::projection::{
    EventPipeline, InMemoryProjection, PipelineError, ProjectionError, ProjectionIdentity, StateEpoch,
};
use crate::rex_client::{RexClient, RexClientError, RexConnection, RexControlClient, RexEndpoint, RexReply};
use crate::service::{RexAdapterService, RexAdapterServiceConfig, ServiceError as RexAdapterServiceError};
use crate::signals::CoreSignalPublisher;

mod driver;

use driver::EventDriver;

type RuntimeSink = JetStreamEventSink<NatsJetStreamClient>;
type RuntimePipeline = EventPipeline<RuntimeSink, SystemClock>;

struct Discovery<S> {
    service: Option<S>,
    started: bool,
}

impl<S> Discovery<S> {
    fn new() -> Self {
        Self {
            service: None,
            started: false,
        }
    }

    async fn install<R, F, T>(
        &mut self,
        mut register: impl FnMut() -> R,
        mut flush: impl FnMut() -> F,
        mut retire: impl FnMut(Option<S>) -> T,
    ) -> Result<(), AdapterError>
    where
        R: Future<Output = Result<S, AdapterError>>,
        F: Future<Output = Result<(), AdapterError>>,
        T: Future<Output = Result<(), AdapterError>>,
    {
        if self.started {
            // Micro service metadata is immutable. Stop the old responder before replacing it.
            retire(self.service.take()).await?;
        }
        let mut backoff = REBUILD_RETRY_INITIAL;
        loop {
            let attempt = timeout(NATS_CONNECT_TIMEOUT, async {
                self.service = Some(register().await?);
                flush().await
            })
            .await
            .unwrap_or(Err(AdapterError::ServiceRegistrationTimeout));
            match attempt {
                Ok(()) => {
                    self.started = true;
                    return Ok(());
                }
                Err(error) if self.started && error.retry_registration() => {
                    // A flush failure can leave an already registered service behind.
                    retire(self.service.take()).await?;
                    tracing::warn!(%error, retry_in_ms = backoff.as_millis() as u64, "retrying Rex discovery registration");
                    sleep(backoff).await;
                    backoff = (backoff * 2).min(REBUILD_RETRY_MAX);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

pub struct Adapter {
    pub settings: Settings,
    pub rex_client: Arc<RexControlClient>,
    pub authorizer: Arc<dyn Authorizer>,
    pub projection: Arc<InMemoryProjection>,
    nats_client: async_nats::Client,
    pipeline: Arc<RuntimePipeline>,
    service_config: RexAdapterServiceConfig,
    signals: CoreSignalPublisher<async_nats::Client>,
    adapter_instance: String,
    rex_version: String,
    connection: RexConnection,
}

impl Adapter {
    /// Connects the process-level dependencies and validates the
    /// operator-provisioned event stream before any NATS service starts.
    pub async fn connect(settings: Settings) -> Result<Self, AdapterError> {
        if matches!(settings.nats.auth, NatsAuth::None)
            && !matches!(
                settings.nats.tls,
                Ok(NatsTls::Enabled {
                    client_cert: Some(_),
                    ..
                })
            )
        {
            return Err(AdapterError::AuthenticationRequired);
        }
        let nats_client = trogon_nats::connect_or_fail(&settings.nats, NATS_CONNECT_TIMEOUT).await?;
        if !nats_client.server_info().auth_required {
            return Err(AdapterError::AuthenticationRequired);
        }
        let jetstream = NatsJetStreamClient::new(async_nats::jetstream::new(nats_client.clone()));
        validate_event_stream(&jetstream).await?;
        let sink = Arc::new(JetStreamEventSink::new(jetstream, JETSTREAM_ACK_TIMEOUT));

        let endpoint = RexEndpoint {
            socket_path: settings.rex_socket.clone(),
            api_revision: REX_API_REVISION,
            api_min_revision: REX_MIN_API_REVISION,
        };
        let (rex_client, connection, version) = connect_rex(endpoint).await?;
        let rex_version = version
            .payload
            .get("rex_version")
            .or_else(|| version.payload.get("version"))
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or(AdapterError::RexVersion)?
            .to_owned();
        let api_server_revision = version
            .payload
            .get("api_revision")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .unwrap_or(connection.api_revision);

        let authorizer = authorizer_from_settings(&settings);
        let state_epoch = StateEpoch::fresh();
        let projection = Arc::new(InMemoryProjection::new(
            state_epoch.clone(),
            connection.rex_instance_id.clone(),
        ));
        let adapter_instance = uuid::Uuid::now_v7().to_string();
        let normalizer = EventNormalizer::new(
            EventContext {
                host: settings.host_alias.clone(),
                rex_host_id: connection.host_id.clone(),
                rex_instance_id: connection.rex_instance_id.clone(),
                state_epoch,
                connection_generation: 0,
                producer: Principal {
                    kind: Some("service".to_owned()),
                    id: Some("rex-nats".to_owned()),
                },
            },
            SystemClock,
        );
        let pipeline = Arc::new(EventPipeline::new(
            sink,
            projection.clone(),
            normalizer,
            adapter_instance.clone(),
        ));
        let service_config = RexAdapterServiceConfig::new(
            settings.host_alias.clone(),
            connection.host_id.clone(),
            connection.rex_instance_id.clone(),
            rex_version.clone(),
            connection.api_revision,
        )
        .with_api_revisions(REX_MIN_API_REVISION, api_server_revision)
        .with_adapter_version(env!("CARGO_PKG_VERSION"));
        let signals = CoreSignalPublisher::new(nats_client.clone());

        Ok(Self {
            settings,
            rex_client,
            authorizer,
            projection,
            nats_client,
            pipeline,
            service_config,
            signals,
            adapter_instance,
            rex_version,
            connection,
        })
    }

    pub fn projection(&self) -> Arc<InMemoryProjection> {
        self.projection.clone()
    }

    /// Covers startup as well as the running adapter with the same shutdown signal.
    pub async fn start_until<F>(settings: Settings, shutdown: F) -> Result<(), AdapterError>
    where
        F: Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        let adapter = tokio::select! {
            biased;
            () = &mut shutdown => return Ok(()),
            result = Self::connect(settings) => result?,
        };
        adapter.run_until(shutdown).await
    }

    pub async fn run(&self) -> Result<(), AdapterError> {
        self.run_until(trogon_std::signal::shutdown_signal()).await
    }

    /// Runs until the supplied shutdown future resolves.
    pub async fn run_until<F>(&self, shutdown: F) -> Result<(), AdapterError>
    where
        F: Future<Output = ()> + Send,
    {
        let identities = self.projection.subscribe_identity();
        let mut discovery = Discovery::new();
        let mut shutdown = Box::pin(shutdown);
        let result = async {
            tokio::select! {
                biased;
                () = &mut shutdown => return Ok(()),
                registered = discovery.install(
                    || self.register(self.service_config.clone()),
                    || self.flush(),
                    stop_service,
                ) => registered?,
            }
            tokio::select! {
                result = self.drive(&mut shutdown) => result,
                result = self.refresh_discovery(&mut discovery, identities) => result,
            }
        }
        .await;
        let stopped = self.stop(discovery).await;
        result.and(stopped)
    }

    async fn register(&self, config: RexAdapterServiceConfig) -> Result<async_nats::service::Service, AdapterError> {
        if !self.nats_client.server_info().auth_required {
            return Err(AdapterError::AuthenticationRequired);
        }
        let adapter = RexAdapterService::new(
            config,
            self.rex_client.clone(),
            self.projection.clone(),
            self.authorizer.clone(),
        );
        Ok(adapter.serve(&self.nats_client).await?)
    }

    async fn flush(&self) -> Result<(), AdapterError> {
        self.nats_client
            .flush()
            .await
            .map_err(|error| AdapterError::NatsFlush(error.to_string()))
    }

    async fn refresh_discovery(
        &self,
        discovery: &mut Discovery<async_nats::service::Service>,
        mut identities: watch::Receiver<Option<ProjectionIdentity>>,
    ) -> Result<(), AdapterError> {
        let config_for = |identity: ProjectionIdentity| RexAdapterServiceConfig {
            rex_host_id: identity.host_id,
            rex_instance_id: identity.rex_instance_id,
            rex_version: identity.rex_version,
            api_revision: identity.api_revision,
            api_server_revision: identity.api_server_revision,
            ..self.service_config.clone()
        };
        let mut current = self.service_config.clone();
        while identities.changed().await.is_ok() {
            let Some(identity) = identities.borrow_and_update().clone() else {
                continue;
            };
            let mut next = config_for(identity);
            if next == current {
                continue;
            }
            discovery
                .install(
                    || {
                        // A second reconnect can supersede the identity during retry backoff.
                        if let Some(identity) = identities.borrow_and_update().clone() {
                            next = config_for(identity);
                        }
                        self.register(next.clone())
                    },
                    || self.flush(),
                    stop_service,
                )
                .await?;
            current = next;
        }
        Err(AdapterError::Projection(ProjectionError::Unavailable))
    }

    async fn drive<F>(&self, shutdown: &mut std::pin::Pin<Box<F>>) -> Result<(), AdapterError>
    where
        F: Future<Output = ()> + Send,
    {
        let driver = EventDriver {
            pipeline: self.pipeline.clone(),
            rex_client: self.rex_client.clone(),
            signals: self.signals.clone(),
            host_alias: self.settings.host_alias.clone(),
            adapter_instance: self.adapter_instance.clone(),
            rex_version: self.rex_version.clone(),
            connection: self.connection.clone(),
            heartbeat_interval: HEARTBEAT_INTERVAL,
        };
        driver.run(shutdown).await
    }

    async fn stop(&self, discovery: Discovery<async_nats::service::Service>) -> Result<(), AdapterError> {
        let stop_result = stop_service(discovery.service).await;
        if discovery.started
            && let Ok(event) = self
                .pipeline
                .current_normalizer()
                .adapter_stopping(&self.adapter_instance, "shutdown")
        {
            let _ = self.pipeline.publish(event).await;
        }
        let drain_result = timeout(NATS_CONNECT_TIMEOUT, self.nats_client.drain())
            .await
            .map_err(|_| AdapterError::NatsDrain("drain timed out".to_owned()))?
            .map_err(|error| AdapterError::NatsDrain(error.to_string()));
        stop_result?;
        drain_result?;
        Ok(())
    }
}

async fn stop_service(service: Option<async_nats::service::Service>) -> Result<(), AdapterError> {
    if let Some(service) = service {
        service
            .stop()
            .await
            .map_err(|error| AdapterError::ServiceStop(error.to_string()))?;
    }
    Ok(())
}

async fn connect_rex(
    endpoint: RexEndpoint,
) -> Result<(Arc<RexControlClient>, RexConnection, RexReply), RexClientError> {
    let mut backoff = REBUILD_RETRY_INITIAL;
    loop {
        let client = Arc::new(RexControlClient::new(endpoint.clone()));
        let attempt = async {
            let connection = client.connect().await?;
            let version = client.server_version().await?;
            Ok((connection, version))
        }
        .await;
        match attempt {
            Ok((connection, version)) => return Ok((client, connection, version)),
            Err(
                error @ (RexClientError::Connect(_)
                | RexClientError::NotConnected
                | RexClientError::Timeout
                | RexClientError::EventSequence { .. }),
            ) => {
                drop(client);
                tracing::warn!(%error, retry_in_ms = backoff.as_millis() as u64, "Rex startup failed, retrying");
                sleep(backoff).await;
                backoff = (backoff * 2).min(REBUILD_RETRY_MAX);
            }
            Err(error) => return Err(error),
        }
    }
}

fn authorizer_from_settings(settings: &Settings) -> Arc<dyn Authorizer> {
    Arc::new(DefaultAuthorizer::new(settings.grants.clone()))
}

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("Rex requires NATS client credentials and a server that requires authentication")]
    AuthenticationRequired,
    #[error("NATS connection failed: {0}")]
    Nats(#[from] ConnectError),
    #[error("Rex connection failed: {0}")]
    Rex(#[from] RexClientError),
    #[error("operator-provisioned REX_EVENTS stream is invalid: {0}")]
    Stream(#[from] StreamValidationError),
    #[error("Rex server.version did not report a Rex version")]
    RexVersion,
    #[error("RexAdapter service failed: {0}")]
    Service(#[from] RexAdapterServiceError),
    #[error("RexAdapter service registration timed out")]
    ServiceRegistrationTimeout,
    #[error("RexAdapter service shutdown failed: {0}")]
    ServiceStop(String),
    #[error("event pipeline failed: {0}")]
    Pipeline(#[from] PipelineError),
    #[error("projection setup failed: {0}")]
    Projection(#[from] ProjectionError),
    #[error("rebuild task failed: {0}")]
    RebuildTask(String),
    #[error("failed to flush NATS subscriptions: {0}")]
    NatsFlush(String),
    #[error("NATS drain failed: {0}")]
    NatsDrain(String),
}

impl AdapterError {
    fn retry_registration(&self) -> bool {
        matches!(
            self,
            Self::ServiceRegistrationTimeout
                | Self::NatsFlush(_)
                | Self::Service(RexAdapterServiceError::Serve(
                    ServeError::Start(_) | ServeError::Endpoint { .. }
                ))
        )
    }
}

#[cfg(test)]
mod tests;
