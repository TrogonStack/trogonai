//! Production providers for the validated relay startup.
//!
//! The startup assembly deliberately keeps four authorities distinct: the
//! protected Connector histories, the protected Broker route, the relay
//! journal, and the independently governed restore fence. Each one is opened
//! from its own typed configuration. There is no default authority and no
//! in-memory substitute in this module.

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::{self, kv};
use trogon_connection_audit::{AuditWriteError, CONNECTION_AUDIT_SUBJECT_PREFIX, ConnectionAuditWriter};
use trogon_connector_control::connection_grants::{ConnectionGrantReadError, ConnectionGrantReader};
use trogon_connector_control::connection_permissions::{ConnectionPermissionReadError, ConnectionPermissionReader};
use trogon_connector_control::runtime::{ConnectorRuntime, RuntimeError};
use trogon_nats::{NatsConfig, RequestClient};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProxyBinding;

use super::super::http_admission::{ConfirmationKeyring, WorkloadConfirmationKeySource};
use super::{LiveAuthority, LiveAuthorityInputs, ProtectedBroker, RelayStartupError, ValidatedRelayStartup};
use crate::acquisition::{BrokerAcquisitionClient, BrokerAcquisitionConfig};
use crate::execution::ingress_admission::{
    ConnectorBindingSource, ConnectorHttpGrantResolver, ConnectorHttpGrantResolverError, ConnectorIngressAdmission,
};
use crate::execution::protected_audit::ConnectionAuditWriterAdapter;
use crate::journal::{
    JetStreamRelayJournal, JournalError, RestoreFence, RestoreFenceError, protected_relay_stream_config,
    provision_jetstream_journal,
};

/// One protected Connector history read by the relay.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectorHistoryConfig {
    events_stream: String,
    snapshots_bucket: String,
    subject_prefix: String,
}

impl ConnectorHistoryConfig {
    #[must_use]
    pub fn new(
        events_stream: impl Into<String>,
        snapshots_bucket: impl Into<String>,
        subject_prefix: impl Into<String>,
    ) -> Self {
        Self {
            events_stream: events_stream.into(),
            snapshots_bucket: snapshots_bucket.into(),
            subject_prefix: subject_prefix.into(),
        }
    }

    #[must_use]
    pub fn events_stream(&self) -> &str {
        &self.events_stream
    }

    #[must_use]
    pub fn snapshots_bucket(&self) -> &str {
        &self.snapshots_bucket
    }

    #[must_use]
    pub fn subject_prefix(&self) -> &str {
        &self.subject_prefix
    }
}

/// Protected Connection, Connector release, and ProviderApp histories.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectorRuntimeConfig {
    events_stream: String,
    snapshots_bucket: String,
    projections_bucket: String,
    catalog_prefix: String,
    app_prefix: String,
    connection_prefix: String,
}

impl ConnectorRuntimeConfig {
    #[must_use]
    pub fn new(
        events_stream: impl Into<String>,
        snapshots_bucket: impl Into<String>,
        projections_bucket: impl Into<String>,
        catalog_prefix: impl Into<String>,
        app_prefix: impl Into<String>,
        connection_prefix: impl Into<String>,
    ) -> Self {
        Self {
            events_stream: events_stream.into(),
            snapshots_bucket: snapshots_bucket.into(),
            projections_bucket: projections_bucket.into(),
            catalog_prefix: catalog_prefix.into(),
            app_prefix: app_prefix.into(),
            connection_prefix: connection_prefix.into(),
        }
    }
}

/// Protected ConnectionAuditFact stream.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConnectionAuditConfig {
    stream_name: String,
    subject_prefix: String,
}

impl ConnectionAuditConfig {
    #[must_use]
    pub fn new(stream_name: impl Into<String>, subject_prefix: impl Into<String>) -> Self {
        Self {
            stream_name: stream_name.into(),
            subject_prefix: subject_prefix.into(),
        }
    }
}

/// The real Connector authority used by the HTTPS relay.
pub type ProductionConnectorAdmission = ConnectorIngressAdmission<
    ConnectionGrantReader,
    ConnectionPermissionReader,
    ConnectorBindingSource,
    ConnectionAuditWriterAdapter,
>;

/// Typed locations of every protected history the relay reads or appends.
///
/// The grant, permission, connection, and audit configurations are separate
/// even when a deployment places several histories in one JetStream stream.
/// Nothing here creates a stream, bucket, or fallback authority.
#[derive(Clone, Debug)]
pub struct ConnectorAuthorityConfig {
    grants: ConnectorHistoryConfig,
    permissions: ConnectorHistoryConfig,
    connections: ConnectorRuntimeConfig,
    audit: ConnectionAuditConfig,
}

impl ConnectorAuthorityConfig {
    #[must_use]
    pub fn new(
        grants: ConnectorHistoryConfig,
        permissions: ConnectorHistoryConfig,
        connections: ConnectorRuntimeConfig,
        audit: ConnectionAuditConfig,
    ) -> Self {
        Self {
            grants,
            permissions,
            connections,
            audit,
        }
    }

    async fn grant_reader(
        &self,
        js: &jetstream::Context,
    ) -> Result<ConnectionGrantReader, ConnectorAuthorityConfigError> {
        let grants_stream = js
            .get_stream(self.grants.events_stream.clone())
            .await
            .map_err(|source| ConnectorAuthorityConfigError::Stream {
                name: self.grants.events_stream.clone(),
                source,
            })?;
        let grants_snapshots = js
            .get_key_value(self.grants.snapshots_bucket.clone())
            .await
            .map_err(|source| ConnectorAuthorityConfigError::Bucket {
                name: self.grants.snapshots_bucket.clone(),
                source,
            })?;
        Ok(ConnectionGrantReader::new(
            js.clone(),
            grants_stream,
            grants_snapshots,
            self.grants.subject_prefix.as_str(),
        )?)
    }

    /// Opens the exact protected histories and builds the production
    /// admission/revalidation adapter.
    pub async fn connect(
        &self,
        js: &jetstream::Context,
    ) -> Result<ProductionConnectorAdmission, ConnectorAuthorityConfigError> {
        let grants = self.grant_reader(js).await?;

        let permissions_stream = js
            .get_stream(self.permissions.events_stream.clone())
            .await
            .map_err(|source| ConnectorAuthorityConfigError::Stream {
                name: self.permissions.events_stream.clone(),
                source,
            })?;
        let permissions_snapshots = js
            .get_key_value(self.permissions.snapshots_bucket.clone())
            .await
            .map_err(|source| ConnectorAuthorityConfigError::Bucket {
                name: self.permissions.snapshots_bucket.clone(),
                source,
            })?;
        let permits = ConnectionPermissionReader::new(
            js.clone(),
            permissions_stream,
            permissions_snapshots,
            self.permissions.subject_prefix.as_str(),
        )?;

        let connection_stream = js
            .get_stream(self.connections.events_stream.clone())
            .await
            .map_err(|source| ConnectorAuthorityConfigError::Stream {
                name: self.connections.events_stream.clone(),
                source,
            })?;
        let connection_snapshots = js
            .get_key_value(self.connections.snapshots_bucket.clone())
            .await
            .map_err(|source| ConnectorAuthorityConfigError::Bucket {
                name: self.connections.snapshots_bucket.clone(),
                source,
            })?;
        let projections = js
            .get_key_value(self.connections.projections_bucket.clone())
            .await
            .map_err(|source| ConnectorAuthorityConfigError::Bucket {
                name: self.connections.projections_bucket.clone(),
                source,
            })?;
        let runtime = ConnectorRuntime::new(
            js.clone(),
            connection_stream,
            connection_snapshots,
            projections,
            self.connections.catalog_prefix.as_str(),
            self.connections.app_prefix.as_str(),
            self.connections.connection_prefix.as_str(),
        )?;
        if self.audit.subject_prefix != CONNECTION_AUDIT_SUBJECT_PREFIX {
            return Err(ConnectorAuthorityConfigError::AuditSubjectPrefix);
        }
        let audit =
            ConnectionAuditWriterAdapter::new(ConnectionAuditWriter::open(js.clone(), &self.audit.stream_name).await?);

        Ok(ConnectorIngressAdmission::new(
            grants,
            permits,
            ConnectorBindingSource::new(runtime),
            audit,
        ))
    }

    /// Builds the live authority with the same real adapter for admission and
    /// post-custody revalidation.
    pub async fn live_authority(
        &self,
        js: &jetstream::Context,
        keys: ConfirmationKeyring,
        bindings: Vec<ProxyBinding>,
        tenant: impl Into<String>,
    ) -> Result<
        LiveAuthority<
            ProductionConnectorAdmission,
            ProductionConnectorAdmission,
            ConnectorHttpGrantResolver<ConnectionGrantReader>,
        >,
        ConnectorAuthorityConfigError,
    > {
        self.live_authority_inner(js, keys, bindings, tenant, None).await
    }

    /// Builds the live authority with the attested-registration key source
    /// required for workload-held grants. Without it, workload grants fail
    /// closed and Session grants keep their existing key path.
    pub async fn live_authority_with_workload_keys(
        &self,
        js: &jetstream::Context,
        keys: ConfirmationKeyring,
        bindings: Vec<ProxyBinding>,
        tenant: impl Into<String>,
        workload_keys: Arc<dyn WorkloadConfirmationKeySource>,
    ) -> Result<
        LiveAuthority<
            ProductionConnectorAdmission,
            ProductionConnectorAdmission,
            ConnectorHttpGrantResolver<ConnectionGrantReader>,
        >,
        ConnectorAuthorityConfigError,
    > {
        self.live_authority_inner(js, keys, bindings, tenant, Some(workload_keys))
            .await
    }

    async fn live_authority_inner(
        &self,
        js: &jetstream::Context,
        keys: ConfirmationKeyring,
        bindings: Vec<ProxyBinding>,
        tenant: impl Into<String>,
        workload_keys: Option<Arc<dyn WorkloadConfirmationKeySource>>,
    ) -> Result<
        LiveAuthority<
            ProductionConnectorAdmission,
            ProductionConnectorAdmission,
            ConnectorHttpGrantResolver<ConnectionGrantReader>,
        >,
        ConnectorAuthorityConfigError,
    > {
        let admission = self.connect(js).await?;
        let mut resolver =
            ConnectorHttpGrantResolver::new(self.grant_reader(js).await?, bindings, keys)?.with_tenant(tenant);
        if let Some(workload_keys) = workload_keys {
            resolver = resolver.with_workload_keys(workload_keys);
        }
        let inputs = LiveAuthorityInputs::new(admission.clone(), admission, resolver);
        Ok(LiveAuthority::Connected(Box::new(inputs)))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectorAuthorityConfigError {
    #[error("could not open the protected JetStream stream '{name}'")]
    Stream {
        name: String,
        #[source]
        source: jetstream::context::GetStreamError,
    },
    #[error("could not open the protected JetStream KV bucket '{name}'")]
    Bucket {
        name: String,
        #[source]
        source: jetstream::context::KeyValueError,
    },
    #[error("the protected ConnectionGrant reader is not usable")]
    Grants(#[from] ConnectionGrantReadError),
    #[error("the protected ConnectionPermission reader is not usable")]
    Permissions(#[from] ConnectionPermissionReadError),
    #[error("the protected Connector runtime is not usable")]
    Runtime(#[from] RuntimeError),
    #[error("the protected connection audit is not usable")]
    Audit(#[from] AuditWriteError),
    #[error("the connection audit subject prefix is not the reviewed layout")]
    AuditSubjectPrefix,
    #[error("the per-request grant resolver is not usable")]
    GrantResolver(#[from] ConnectorHttpGrantResolverError),
}

/// NATS connection for the restore authority. It is intentionally separate
/// from the journal's JetStream context so a restored history cannot carry its
/// own epoch authority.
#[derive(Clone, Debug)]
pub struct RestoreFenceConfig {
    nats: NatsConfig,
    connect_timeout: Duration,
}

impl RestoreFenceConfig {
    pub fn new(nats: NatsConfig, connect_timeout: Duration) -> Result<Self, RestoreFenceConfigError> {
        if connect_timeout.is_zero() {
            return Err(RestoreFenceConfigError::ConnectTimeout);
        }
        Ok(Self { nats, connect_timeout })
    }

    /// Opens the operator-provisioned fence. The bucket is not created here.
    pub async fn open(&self) -> Result<RestoreFence, RestoreFenceConfigError> {
        let client = trogon_nats::connect(&self.nats, self.connect_timeout)
            .await
            .map_err(RestoreFenceConfigError::Connect)?;
        RestoreFence::open(&jetstream::new(client))
            .await
            .map_err(RestoreFenceConfigError::Fence)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RestoreFenceConfigError {
    #[error("the restore-fence NATS connect timeout must be non-zero")]
    ConnectTimeout,
    #[error("could not connect to the independently configured restore-fence NATS")]
    Connect(#[source] trogon_nats::ConnectError),
    #[error("could not open the independently configured restore fence")]
    Fence(#[source] RestoreFenceError),
}

/// The relay journal and its separately governed restore authority.
#[derive(Clone, Debug)]
pub struct RelayJournalConfig {
    stream_name: String,
    subject_prefix: String,
    snapshots_bucket: String,
    restore_fence: RestoreFenceConfig,
}

impl RelayJournalConfig {
    #[must_use]
    pub fn new(
        stream_name: impl Into<String>,
        subject_prefix: impl Into<String>,
        snapshots_bucket: impl Into<String>,
        restore_fence: RestoreFenceConfig,
    ) -> Self {
        Self {
            stream_name: stream_name.into(),
            subject_prefix: subject_prefix.into(),
            snapshots_bucket: snapshots_bucket.into(),
            restore_fence,
        }
    }

    /// Opens the restore fence from its independent NATS authority, then
    /// provisions or validates the protected journal stream and snapshots.
    pub async fn open(&self, js: &jetstream::Context) -> Result<JetStreamRelayJournal, RelayJournalConfigError> {
        let restore_fence = self.restore_fence.open().await?;
        let stream = protected_relay_stream_config(self.stream_name.clone(), self.subject_prefix.clone())?;
        let snapshots = kv::Config {
            bucket: self.snapshots_bucket.clone(),
            ..Default::default()
        };
        Ok(provision_jetstream_journal(js, stream, snapshots, self.subject_prefix.clone(), restore_fence).await?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayJournalConfigError {
    #[error(transparent)]
    RestoreFence(#[from] RestoreFenceConfigError),
    #[error("the protected relay journal is not usable")]
    Journal(#[from] JournalError),
}

/// The fully typed production runtime assembled by [`ValidatedRelayStartup`].
pub type ProductionRelayRuntime<N> = super::RelayRuntime<
    JetStreamRelayJournal,
    BrokerAcquisitionClient<N>,
    ProductionConnectorAdmission,
    ProductionConnectorAdmission,
    ConnectorHttpGrantResolver<ConnectionGrantReader>,
>;

/// Every provider the production entry point needs. All fields are required;
/// there is no optional authority that can silently fall back.
#[derive(Clone, Debug)]
pub struct RelayProductionInputs<N> {
    pub journal: RelayJournalConfig,
    pub journal_js: jetstream::Context,
    pub broker_nats: N,
    pub broker: BrokerAcquisitionConfig,
    pub authority: ConnectorAuthorityConfig,
    pub authority_js: jetstream::Context,
    pub confirmation_keys: ConfirmationKeyring,
}

impl<N: RequestClient> ProtectedBroker<BrokerAcquisitionClient<N>> {
    /// Connects the protected Broker client to the startup input.
    #[must_use]
    pub fn from_acquisition_config(nats: N, config: BrokerAcquisitionConfig) -> Self {
        Self::Connected(BrokerAcquisitionClient::new(nats, config))
    }
}

impl ValidatedRelayStartup {
    /// Builds the production relay from real typed provider configuration.
    ///
    /// The caller supplies separate JetStream contexts for journal and
    /// authority history, plus the Broker client's scoped NATS transport. The
    /// restore fence is opened from its own NATS configuration. Every provider
    /// is required; missing or unwired inputs stop startup.
    pub fn build_production<N>(
        self,
        inputs: RelayProductionInputs<N>,
    ) -> impl std::future::Future<Output = Result<ProductionRelayRuntime<N>, RelayStartupError>> + Send
    where
        N: RequestClient + 'static,
    {
        self.build_native(inputs, super::EgressPolicy::reviewed())
    }

    /// Uses all production authorities with a loopback-only provider transport.
    #[cfg(any(test, feature = "test-support"))]
    pub fn build_production_for_loopback_fixture<N>(
        self,
        inputs: RelayProductionInputs<N>,
    ) -> impl std::future::Future<Output = Result<ProductionRelayRuntime<N>, RelayStartupError>> + Send
    where
        N: RequestClient + 'static,
    {
        self.build_native(inputs, super::EgressPolicy::loopback_fixture())
    }

    async fn build_native<N>(
        self,
        inputs: RelayProductionInputs<N>,
        egress: super::EgressPolicy,
    ) -> Result<ProductionRelayRuntime<N>, RelayStartupError>
    where
        N: RequestClient + 'static,
    {
        let RelayProductionInputs {
            journal,
            journal_js,
            broker_nats,
            broker,
            authority,
            authority_js,
            confirmation_keys,
        } = inputs;
        let bindings = self.config.bindings.clone();
        let audit_writer = ConnectionAuditWriter::open(authority_js.clone(), &authority.audit.stream_name)
            .await
            .map_err(ConnectorAuthorityConfigError::from)?;
        let authority = authority
            .live_authority(&authority_js, confirmation_keys, bindings, self.config.tenant.clone())
            .await?;
        let broker = ProtectedBroker::from_acquisition_config(broker_nats, broker);
        let subject_prefix = journal.subject_prefix.clone();
        let journal = journal.open(&journal_js).await?;
        let completion_audit = super::CompletionAuditOutbox::open(journal.clone(), audit_writer, subject_prefix)
            .await
            .map_err(RelayStartupError::CompletionAudit)?;
        let mut runtime =
            self.build_with_egress(egress, super::ProtectedJournal::Connected(journal), broker, authority)?;
        runtime.completion_audit = Some(completion_audit);
        Ok(runtime)
    }
}
