use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream;
use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use trogon_connection_audit::CONNECTION_AUDIT_SUBJECT_PREFIX;
use trogon_connector_relay::execution::http_ingress::{IngressLimits, TrustedHttpsOrigin};
use trogon_connector_relay::{
    BrokerAcquisitionConfig, BrokerRoute, BrokerServiceXkey, ConfirmationKeyring, ConnectionAuditConfig,
    ConnectorAuthorityConfig, ConnectorHistoryConfig, ConnectorRuntimeConfig, ExecutorXkey, HttpsListenerConfig,
    OwnerFence, RegisteredResponsePolicy, RelayJournalConfig, RelayProductionInputs, RelayStartupConfig, RelayTlsFiles,
    RestoreFenceConfig,
};
use trogon_nats::{ClientCertificate, Location, NKeySeed, NatsAuth, NatsConfig, NatsTls};
use trogon_std::fs::{ReadFile, SystemFs};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{HttpRequestRestrictions, ProxyBinding};
use trogonai_connections_proto::catalog::v1alpha1::ProxyProfile;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::WorkloadPrincipal;
use zeroize::Zeroizing;

mod constants;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RelayProcessConfig {
    listen: SocketAddr,
    tls: ListenerTls,
    owner_fence: u64,
    tenant: String,
    bindings: Vec<ProxyBinding>,
    #[serde(default)]
    confirmation_jwks: Vec<serde_json::Value>,
    #[serde(default)]
    llm_gateway_keys: Vec<GatewayKey>,
    profile: ProxyProfile,
    #[serde(default)]
    restrictions: Vec<HttpRequestRestrictions>,
    response_policy: Option<PathBuf>,
    authority: AuthorityConfig,
    journal: JournalConfig,
    broker: BrokerConfig,
    #[cfg(feature = "test-support")]
    #[serde(default)]
    loopback_oauth_fixture: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GatewayKey {
    principal: WorkloadPrincipal,
    public_jwk: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListenerTls {
    certificate_chain: PathBuf,
    private_key: PathBuf,
    client_ca: Option<PathBuf>,
    #[serde(default)]
    supervisor_only_network: bool,
}

impl ListenerTls {
    fn files(self, listen: SocketAddr, base: &Path) -> Result<RelayTlsFiles> {
        ensure!(
            self.client_ca.is_some() || listen.ip().is_loopback() || self.supervisor_only_network,
            "a non-loopback relay requires mTLS or a supervisor-only listener network"
        );
        let tls = RelayTlsFiles::new(base.join(self.certificate_chain), base.join(self.private_key));
        Ok(match self.client_ca {
            Some(ca) => tls.with_client_trust_anchors(base.join(ca)),
            None => tls,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthorityConfig {
    nats: NatsEndpoint,
    grants: HistoryConfig,
    permissions: HistoryConfig,
    connections: ConnectionsConfig,
    audit_stream: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryConfig {
    stream: String,
    snapshots: String,
    subject_prefix: String,
}

impl From<HistoryConfig> for ConnectorHistoryConfig {
    fn from(history: HistoryConfig) -> Self {
        Self::new(history.stream, history.snapshots, history.subject_prefix)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectionsConfig {
    stream: String,
    snapshots: String,
    projections: String,
    catalog_prefix: String,
    app_prefix: String,
    connection_prefix: String,
}

impl From<ConnectionsConfig> for ConnectorRuntimeConfig {
    fn from(connections: ConnectionsConfig) -> Self {
        Self::new(
            connections.stream,
            connections.snapshots,
            connections.projections,
            connections.catalog_prefix,
            connections.app_prefix,
            connections.connection_prefix,
        )
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JournalConfig {
    nats: NatsEndpoint,
    stream: String,
    subject_prefix: String,
    snapshots: String,
    restore: NatsEndpoint,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrokerConfig {
    tenant_account: Option<String>,
    nats: NatsEndpoint,
    runtime_service: String,
    service_xkey: String,
    executor_xkey_file: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NatsEndpoint {
    servers: Vec<String>,
    authentication: NatsAuthentication,
    #[serde(default)]
    tls: NatsTransport,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum NatsAuthentication {
    CredentialsFile {
        path: PathBuf,
    },
    NkeyFile {
        path: PathBuf,
    },
    #[cfg(any(test, feature = "test-support"))]
    AnonymousLoopback,
}

#[derive(Default, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum NatsTransport {
    #[default]
    SystemTls,
    Tls {
        ca: Option<PathBuf>,
        client: Option<NatsCertificate>,
    },
    Plaintext,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NatsCertificate {
    certificate: PathBuf,
    key: PathBuf,
}

impl NatsEndpoint {
    fn into_native(self, base: &Path) -> Result<NatsConfig> {
        ensure!(
            !self.servers.is_empty()
                && self
                    .servers
                    .iter()
                    .all(|server| !server.contains('@') && server.parse::<async_nats::ServerAddr>().is_ok()),
            "NATS servers must be present and contain no inline authentication"
        );
        let authentication = match self.authentication {
            NatsAuthentication::CredentialsFile { path } => NatsAuth::Credentials(Location::Path(base.join(path))),
            NatsAuthentication::NkeyFile { path } => NatsAuth::NKey(NKeySeed::File(Location::Path(base.join(path)))),
            #[cfg(any(test, feature = "test-support"))]
            NatsAuthentication::AnonymousLoopback => {
                ensure!(
                    self.servers.iter().all(|server| {
                        let address = server.strip_prefix("nats://").unwrap_or(server);
                        address
                            .parse::<SocketAddr>()
                            .is_ok_and(|address| address.ip().is_loopback())
                    }),
                    "anonymous NATS authentication requires loopback socket addresses"
                );
                NatsAuth::None
            }
        };
        let tls = match self.tls {
            NatsTransport::SystemTls => NatsTls::default(),
            NatsTransport::Tls { ca, client } => NatsTls::Enabled {
                ca: ca.map(|path| Location::Path(base.join(path))),
                client_cert: client.map(|client| ClientCertificate {
                    cert: Location::Path(base.join(client.certificate)),
                    key: Location::Path(base.join(client.key)),
                }),
            },
            NatsTransport::Plaintext => NatsTls::Disabled,
        };
        Ok(NatsConfig::new(self.servers, authentication).with_tls(tls))
    }
}

impl RelayProcessConfig {
    pub(super) async fn serve(path: &Path, shutdown: CancellationToken) -> Result<()> {
        let base = path
            .parent()
            .context("relay configuration has no containing directory")?;
        let contents = Zeroizing::new(SystemFs.read_to_string(path).context("read the relay configuration")?);
        let config: Self = serde_json::from_str(&contents).map_err(|error| {
            anyhow::anyhow!(
                "invalid relay configuration at line {}, column {}",
                error.line(),
                error.column()
            )
        })?;
        drop(contents);
        config.run(base, shutdown).await
    }

    async fn run(self, base: &Path, shutdown: CancellationToken) -> Result<()> {
        let Self {
            listen,
            tls,
            owner_fence,
            tenant,
            bindings,
            confirmation_jwks,
            llm_gateway_keys,
            profile,
            restrictions,
            response_policy,
            authority,
            journal,
            broker,
            #[cfg(feature = "test-support")]
            loopback_oauth_fixture,
        } = self;
        #[cfg(feature = "test-support")]
        ensure!(
            !loopback_oauth_fixture || listen.ip().is_loopback(),
            "the OAuth fixture is only available on a loopback listener"
        );
        ensure!(
            !journal
                .restore
                .servers
                .iter()
                .any(|server| { journal.nats.servers.contains(server) || authority.nats.servers.contains(server) }),
            "the restore fence must use independently configured NATS servers"
        );
        let confirmation_keys = ConfirmationKeyring::from_registered_jwks(
            &tenant,
            &confirmation_jwks,
            llm_gateway_keys
                .into_iter()
                .map(|registration| (registration.principal, registration.public_jwk)),
        )?;
        let first_binding = bindings.first().context("the relay serves no bindings")?;
        let origin = TrustedHttpsOrigin::parse(&first_binding.relay_origin)?;
        let listener = HttpsListenerConfig::new(origin, OwnerFence::new(owner_fence)?, IngressLimits::default());
        let mut startup = RelayStartupConfig::new(
            listen,
            tls.files(listen, base)?,
            listener,
            tenant.clone(),
            bindings,
            profile,
        )
        .with_restrictions(restrictions);
        if let Some(path) = response_policy {
            let policy = SystemFs
                .read_to_string(&base.join(path))
                .context("read the registered response policy")?;
            startup = startup.with_registered_response_policy(RegisteredResponsePolicy::new(policy.into_bytes()));
        }
        let startup = startup.validate()?;
        let authority_nats = authority.nats.into_native(base)?;
        let journal_nats = journal.nats.into_native(base)?;
        let restore_nats = journal.restore.into_native(base)?;
        let broker_nats = broker.nats.into_native(base)?;
        let broker_route = BrokerRoute::for_account(
            &tenant,
            broker.tenant_account.as_deref().unwrap_or(&tenant),
            &broker.runtime_service,
        )?;
        let inbox_prefix = broker_route.inbox_prefix()?;
        let executor_key = Zeroizing::new(
            SystemFs
                .read_to_string(&base.join(broker.executor_xkey_file))
                .context("read the executor reply xkey")?,
        );
        let broker = BrokerAcquisitionConfig::new(
            broker_route,
            BrokerServiceXkey::from_public_key(&broker.service_xkey)?,
            ExecutorXkey::from_seed(executor_key.trim())?,
            constants::BROKER_TIMEOUT,
        )?;
        drop(executor_key);
        let journal = RelayJournalConfig::new(
            journal.stream,
            journal.subject_prefix,
            journal.snapshots,
            RestoreFenceConfig::new(restore_nats, constants::CONNECT_TIMEOUT)?,
        );
        let authority = ConnectorAuthorityConfig::new(
            authority.grants.into(),
            authority.permissions.into(),
            authority.connections.into(),
            ConnectionAuditConfig::new(authority.audit_stream, CONNECTION_AUDIT_SUBJECT_PREFIX),
        );
        let (journal_js, authority_js, broker_nats) = tokio::try_join!(
            connect_jetstream(&journal_nats),
            connect_jetstream(&authority_nats),
            async {
                trogon_nats::connect_once_with_inbox_prefix(
                    &broker_nats,
                    broker_nats.auth.clone(),
                    constants::CONNECT_TIMEOUT,
                    &inbox_prefix,
                )
                .await
                .context("connect the scoped Broker route")
            },
        )?;
        let inputs = RelayProductionInputs {
            journal,
            journal_js,
            broker_nats,
            broker,
            authority,
            authority_js,
            confirmation_keys,
        };
        #[cfg(feature = "test-support")]
        if loopback_oauth_fixture {
            let runtime = startup.build_production_for_loopback_fixture(inputs).await?;
            return runtime.run(shutdown).await.map_err(Into::into);
        }
        startup.build_production(inputs).await?.run(shutdown).await?;
        Ok(())
    }
}

async fn connect_jetstream(config: &NatsConfig) -> Result<jetstream::Context> {
    let client = trogon_nats::connect_once(config, config.auth.clone(), constants::CONNECT_TIMEOUT)
        .await
        .context("connect a protected JetStream authority")?;
    Ok(jetstream::new(client))
}

#[cfg(test)]
mod tests;
