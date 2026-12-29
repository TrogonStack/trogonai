use async_nats::jetstream;
use serde::Deserialize;
use trogon_decider_runtime::StreamRead;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::{NatsConfig, NatsToken};
use trogon_session_plan::{
    AgentConfigurationArtifactReader, AgentConfigurationArtifactStoreConfig, AgentRevisionHistoryConfig,
    AgentRevisionReader,
};
use trogon_session_store::{SessionKey, SessionStreamProfile};
use trogon_std::env::ReadEnv;

use crate::TenantAccount;
use crate::constants::NATS_CONNECT_TIMEOUT;

use super::AuthorityNats;
use super::ConnectorAuthoritiesError::{self, InvalidReadySessionHistory};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadySessionHistoryWire {
    nats: AuthorityNats,
    tenant: String,
    namespace: String,
    reader_service: String,
    events_stream: String,
    snapshots_bucket: String,
    minimum_replicas: usize,
    agent_configuration_artifacts: Option<AgentStorageWire>,
    agent_revision_history: Option<AgentStorageWire>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentStorageWire {
    nats: AuthorityNats,
    events_stream: String,
    subject_prefix: String,
    minimum_replicas: usize,
}

#[derive(Clone)]
struct AgentStorage<C> {
    nats: NatsConfig,
    storage: C,
}

#[derive(Clone)]
pub(in crate::broker::startup) struct ReadySessionHistory {
    nats: NatsConfig,
    pub(in crate::broker::startup) tenant: TenantAccount,
    pub(in crate::broker::startup) namespace: NatsToken,
    pub(in crate::broker::startup) reader: SubjectPrincipal,
    profile: SessionStreamProfile,
    snapshots_bucket: NatsToken,
    artifacts: Option<AgentStorage<AgentConfigurationArtifactStoreConfig>>,
    revisions: Option<AgentStorage<AgentRevisionHistoryConfig>>,
}

impl ReadySessionHistoryWire {
    pub(super) fn resolve(self, env: &impl ReadEnv) -> Result<ReadySessionHistory, ConnectorAuthoritiesError> {
        let tenant = TenantAccount::parse(&self.tenant).map_err(|_| InvalidReadySessionHistory)?;
        let namespace = NatsToken::new(self.namespace).map_err(|_| InvalidReadySessionHistory)?;
        let reader =
            SubjectPrincipal::from_tokens("service", &self.reader_service).map_err(|_| InvalidReadySessionHistory)?;
        let snapshots_bucket = NatsToken::new(self.snapshots_bucket).map_err(|_| InvalidReadySessionHistory)?;
        let profile = SessionStreamProfile::new(self.events_stream, namespace.clone(), self.minimum_replicas)?;
        let artifacts = self
            .agent_configuration_artifacts
            .map(|wire| -> Result<_, ConnectorAuthoritiesError> {
                Ok(AgentStorage {
                    nats: wire.nats.resolve(env)?,
                    storage: AgentConfigurationArtifactStoreConfig::new(
                        wire.events_stream,
                        wire.subject_prefix,
                        wire.minimum_replicas,
                    )?,
                })
            })
            .transpose()?;
        let revisions = self
            .agent_revision_history
            .map(|wire| -> Result<_, ConnectorAuthoritiesError> {
                Ok(AgentStorage {
                    nats: wire.nats.resolve(env)?,
                    storage: AgentRevisionHistoryConfig::new(
                        wire.events_stream,
                        wire.subject_prefix,
                        wire.minimum_replicas,
                    )?,
                })
            })
            .transpose()?;
        Ok(ReadySessionHistory {
            nats: self.nats.resolve(env)?,
            tenant,
            namespace,
            reader,
            profile,
            snapshots_bucket,
            artifacts,
            revisions,
        })
    }
}

impl ReadySessionHistory {
    pub(in crate::broker::startup) async fn retained_generations(
        &self,
        series: &trogon_sealing::SeriesId,
    ) -> Result<trogon_session_store::OldestRetainedSessionGenerationReader, ConnectorAuthoritiesError> {
        if series.tenant().as_str() != self.tenant.as_str()
            || self.stream_name() != crate::session_lease_access::SESSION_EVENTS_STORE
        {
            return Err(InvalidReadySessionHistory);
        }
        let js = trogon_nats::connect(&self.nats, NATS_CONNECT_TIMEOUT)
            .await
            .map(jetstream::new)
            .map_err(ConnectorAuthoritiesError::ReadySessionConnect)?;
        Ok(
            trogon_session_store::OldestRetainedSessionGenerationReader::open(js, &self.profile, series.clone())
                .await?,
        )
    }

    pub(in crate::broker::startup) async fn open_agent_revisions(
        &self,
    ) -> Result<AgentRevisionReader, ConnectorAuthoritiesError> {
        let revisions = self
            .revisions
            .as_ref()
            .ok_or(ConnectorAuthoritiesError::MissingAgentRevisionHistory)?;
        let artifacts = Box::pin(self.open_artifacts()).await?;
        let js = Box::pin(trogon_nats::connect(&revisions.nats, NATS_CONNECT_TIMEOUT))
            .await
            .map(jetstream::new)
            .map_err(ConnectorAuthoritiesError::AgentRevisionConnect)?;
        let reader = AgentRevisionReader::open(js, revisions.storage.clone()).await?;
        Ok(reader.with_artifact_reader(artifacts))
    }

    pub(in crate::broker::startup) async fn open_artifacts(
        &self,
    ) -> Result<AgentConfigurationArtifactReader, ConnectorAuthoritiesError> {
        let artifacts = self
            .artifacts
            .as_ref()
            .ok_or(ConnectorAuthoritiesError::MissingAgentConfigurationArtifacts)?;
        let js = trogon_nats::connect(&artifacts.nats, NATS_CONNECT_TIMEOUT)
            .await
            .map(jetstream::new)
            .map_err(ConnectorAuthoritiesError::AgentConfigurationArtifactsConnect)?;
        Ok(AgentConfigurationArtifactReader::open(&js, artifacts.storage.clone()).await?)
    }

    /// The configured Session events stream, which names the sealing series.
    pub(in crate::broker::startup) fn stream_name(&self) -> &str {
        self.profile.stream_name()
    }

    /// Replica floor the configured Session history reader authenticates.
    pub(in crate::broker::startup) fn minimum_replicas(&self) -> usize {
        self.profile.minimum_replicas()
    }

    pub(in crate::broker::startup) async fn open(
        &self,
    ) -> Result<impl StreamRead<SessionKey> + 'static, ConnectorAuthoritiesError> {
        let js = trogon_nats::connect(&self.nats, NATS_CONNECT_TIMEOUT)
            .await
            .map(jetstream::new)
            .map_err(ConnectorAuthoritiesError::ReadySessionConnect)?;
        Ok(self.profile.open_read_only(js, self.snapshots_bucket.as_str()).await?)
    }
}
