//! Standalone Key Custody process composition.
//!
//! The process owns the protected JetStream stores and the OpenBao authority
//! needed by the existing assembly. It deliberately exposes no remote
//! operation ingress: the key-custody contract has no service definition or
//! authenticated transport for caller claims. Startup therefore proves the
//! configured stores and authorities, catches the rebuildable projection up
//! from authoritative history, and supervises that work until shutdown.

use std::collections::BTreeSet;
use std::io;
use std::io::Write as _;
use std::net::{IpAddr, SocketAddr};
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream;
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;
use trogon_key_management_openbao::{PublicEgress, SystemDnsResolver};
use trogon_nats::{ConnectError, CredentialValue, Location, NKeySeed, NatsAuth, NatsConfig, NatsTls};
use trogon_std::SecretString;
use trogon_std::fs::SystemFs;

use crate::assembly::{KeyCustodyStoreConfig, ProjectionCatchUpError, ScopedKeyCustodyAssemblyError};
use crate::data_plane::{FileJwtAssertion, FileJwtAssertionError, JwtWorkloadCredential, OpenBaoDataPlaneAuth};
use crate::openbao_binding_validation::{
    OpenBaoRegistrationTokenSource, OpenBaoRegistrationTransport, OpenBaoTokenScope, OpenBaoTokenSource,
};

mod openbao;

pub use openbao::{AppRoleOpenBaoTokenSource, AppRoleOpenBaoTokenSourceError};

mod constants;

use constants::{
    CONFIG_VERSION, DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_MAX_LEASE_SECONDS, DEFAULT_OPENBAO_TIMEOUT_MS,
    DEFAULT_PROJECTION_INTERVAL_MS, DEFAULT_SHUTDOWN_TIMEOUT_MS, READINESS_SCHEMA,
};

/// Fully typed configuration for the standalone process. Paths are resolved
/// relative to the configuration file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyCustodyProcessConfig {
    version: u32,
    nats: NatsProcessConfig,
    openbao: OpenBaoProcessConfig,
    #[serde(default)]
    storage: StorageProcessConfig,
    #[serde(default = "default_projection_interval")]
    projection_interval_ms: Option<u64>,
    #[serde(default = "default_shutdown_timeout")]
    shutdown_timeout_ms: u64,
    #[serde(skip)]
    base_dir: PathBuf,
}

impl KeyCustodyProcessConfig {
    pub fn from_path(path: &Path) -> Result<Self, KeyCustodyProcessConfigError> {
        let contents = std::fs::read(path).map_err(|source| KeyCustodyProcessConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        Self::from_json(&contents, base)
    }

    pub fn from_json(contents: &[u8], base_dir: &Path) -> Result<Self, KeyCustodyProcessConfigError> {
        let mut config: Self =
            serde_json::from_slice(contents).map_err(|source| KeyCustodyProcessConfigError::Json {
                path: base_dir.to_path_buf(),
                source,
            })?;
        config.base_dir = base_dir.to_path_buf();
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<(), KeyCustodyProcessConfigError> {
        if self.version != CONFIG_VERSION {
            return Err(KeyCustodyProcessConfigError::Version {
                actual: self.version,
                expected: CONFIG_VERSION,
            });
        }
        self.nats.validate()?;
        self.storage.validate()?;
        if self.shutdown_timeout_ms == 0 {
            return Err(KeyCustodyProcessConfigError::ZeroDuration("shutdown_timeout_ms"));
        }
        if self.projection_interval_ms == Some(0) {
            return Err(KeyCustodyProcessConfigError::ZeroDuration("projection_interval_ms"));
        }
        self.openbao.validate()?;
        Ok(())
    }

    fn resolve(&self) -> Result<ResolvedProcessConfig, KeyCustodyProcessConfigError> {
        let base = if self.base_dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            &self.base_dir
        };
        let nats = self.nats.resolve(base)?;
        let storage = self.storage.resolve();
        validate_storage(&storage)?;
        let openbao = self.openbao.resolve(base)?;
        let projection_interval = self.projection_interval_ms.map(Duration::from_millis);
        Ok(ResolvedProcessConfig {
            nats,
            storage,
            openbao,
            projection_interval,
            nats_timeout: Duration::from_millis(self.nats.connect_timeout_ms),
            openbao_timeout: Duration::from_millis(self.openbao.timeout_ms),
            shutdown_timeout: Duration::from_millis(self.shutdown_timeout_ms),
        })
    }
}

fn default_projection_interval() -> Option<u64> {
    Some(DEFAULT_PROJECTION_INTERVAL_MS)
}

fn default_shutdown_timeout() -> u64 {
    DEFAULT_SHUTDOWN_TIMEOUT_MS
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NatsProcessConfig {
    servers: Vec<String>,
    authentication: NatsAuthenticationConfig,
    #[serde(default)]
    transport: NatsTransportConfig,
    #[serde(default = "default_connect_timeout")]
    connect_timeout_ms: u64,
}

fn default_connect_timeout() -> u64 {
    DEFAULT_CONNECT_TIMEOUT_MS
}

impl NatsProcessConfig {
    fn validate(&self) -> Result<(), KeyCustodyProcessConfigError> {
        if self.servers.is_empty() {
            return Err(KeyCustodyProcessConfigError::NatsServers);
        }
        if self.connect_timeout_ms == 0 {
            return Err(KeyCustodyProcessConfigError::ZeroDuration("nats.connect_timeout_ms"));
        }
        for server in &self.servers {
            if server.contains('@') || server.parse::<async_nats::ServerAddr>().is_err() {
                return Err(KeyCustodyProcessConfigError::NatsServer);
            }
        }
        if matches!(&self.transport, NatsTransportConfig::PlaintextLoopback) {
            for server in &self.servers {
                if loopback_socket(server).is_none() {
                    return Err(KeyCustodyProcessConfigError::PlaintextNatsNotLoopback);
                }
            }
        }
        if let NatsTransportConfig::Tls {
            ca_file: _,
            client_certificate: Some(certificate),
        } = &self.transport
            && (certificate.certificate.as_os_str().is_empty() || certificate.private_key.as_os_str().is_empty())
        {
            return Err(KeyCustodyProcessConfigError::NatsClientCertificate);
        }
        Ok(())
    }

    fn resolve(&self, base: &Path) -> Result<NatsConfig, KeyCustodyProcessConfigError> {
        let authentication = match &self.authentication {
            NatsAuthenticationConfig::CredentialsFile { path } => {
                NatsAuth::Credentials(Location::Path(base.join(path)))
            }
            NatsAuthenticationConfig::NkeyFile { path } => {
                NatsAuth::NKey(NKeySeed::File(Location::Path(base.join(path))))
            }
            NatsAuthenticationConfig::UserPassword {
                username,
                password_file,
            } => {
                if username.trim().is_empty() || username.chars().any(char::is_control) {
                    return Err(KeyCustodyProcessConfigError::NatsUsername);
                }
                let path = base.join(password_file);
                let contents =
                    std::fs::read_to_string(&path).map_err(|source| KeyCustodyProcessConfigError::SecretFile {
                        kind: "NATS password",
                        path: path.clone(),
                        source,
                    })?;
                let password = contents.trim_end_matches(['\r', '\n']);
                let password =
                    SecretString::new(password).map_err(|_| KeyCustodyProcessConfigError::EmptySecretFile {
                        kind: "NATS password",
                        path,
                    })?;
                NatsAuth::UserPassword {
                    user: username.clone(),
                    password: CredentialValue::Literal(password),
                }
            }
        };
        let tls = match &self.transport {
            NatsTransportConfig::PlaintextLoopback => NatsTls::Disabled,
            NatsTransportConfig::Tls {
                ca_file,
                client_certificate,
            } => NatsTls::Enabled {
                ca: ca_file.as_ref().map(|path| Location::Path(base.join(path))),
                client_cert: client_certificate
                    .as_ref()
                    .map(|certificate| trogon_nats::tls::ClientCertificate {
                        cert: Location::Path(base.join(&certificate.certificate)),
                        key: Location::Path(base.join(&certificate.private_key)),
                    }),
            },
        };
        Ok(NatsConfig::new(self.servers.clone(), authentication).with_tls(tls))
    }
}

fn loopback_socket(server: &str) -> Option<SocketAddr> {
    let address = server.strip_prefix("nats://").unwrap_or(server);
    address
        .parse::<SocketAddr>()
        .ok()
        .filter(|address| address.ip().is_loopback())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum NatsAuthenticationConfig {
    CredentialsFile { path: PathBuf },
    NkeyFile { path: PathBuf },
    UserPassword { username: String, password_file: PathBuf },
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum NatsTransportConfig {
    Tls {
        #[serde(default)]
        ca_file: Option<PathBuf>,
        #[serde(default)]
        client_certificate: Option<NatsClientCertificate>,
    },
    PlaintextLoopback,
}

impl Default for NatsTransportConfig {
    fn default() -> Self {
        Self::Tls {
            ca_file: None,
            client_certificate: None,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NatsClientCertificate {
    certificate: PathBuf,
    private_key: PathBuf,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StorageProcessConfig {
    registration_snapshots_bucket: Option<String>,
    default_key_snapshots_bucket: Option<String>,
    projection_bucket: Option<String>,
    key_state_observations_bucket: Option<String>,
    key_ref_claims_bucket: Option<String>,
    binding_records_bucket: Option<String>,
}

impl StorageProcessConfig {
    fn validate(&self) -> Result<(), KeyCustodyProcessConfigError> {
        validate_storage(&self.resolve())
    }

    fn resolve(&self) -> KeyCustodyStoreConfig {
        let defaults = KeyCustodyStoreConfig::default();
        KeyCustodyStoreConfig {
            registration_snapshots_bucket: self
                .registration_snapshots_bucket
                .clone()
                .unwrap_or(defaults.registration_snapshots_bucket),
            default_key_snapshots_bucket: self
                .default_key_snapshots_bucket
                .clone()
                .unwrap_or(defaults.default_key_snapshots_bucket),
            projection_bucket: self.projection_bucket.clone().unwrap_or(defaults.projection_bucket),
            key_state_observations_bucket: self
                .key_state_observations_bucket
                .clone()
                .unwrap_or(defaults.key_state_observations_bucket),
            key_ref_claims_bucket: self
                .key_ref_claims_bucket
                .clone()
                .unwrap_or(defaults.key_ref_claims_bucket),
            binding_records_bucket: self
                .binding_records_bucket
                .clone()
                .unwrap_or(defaults.binding_records_bucket),
        }
    }
}

fn validate_storage(config: &KeyCustodyStoreConfig) -> Result<(), KeyCustodyProcessConfigError> {
    let configured = [
        &config.registration_snapshots_bucket,
        &config.default_key_snapshots_bucket,
        &config.projection_bucket,
        &config.key_state_observations_bucket,
        &config.key_ref_claims_bucket,
        &config.binding_records_bucket,
    ];
    let mut distinct = BTreeSet::new();
    for bucket in configured {
        if bucket.is_empty() || bucket.chars().any(char::is_control) {
            return Err(KeyCustodyProcessConfigError::StoreBucket);
        }
        if !distinct.insert(bucket) {
            return Err(KeyCustodyProcessConfigError::DuplicateStoreBucket(bucket.clone()));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenBaoProcessConfig {
    address: String,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    ca_file: Option<PathBuf>,
    #[serde(default)]
    client_certificate: Option<OpenBaoClientCertificate>,
    #[serde(default)]
    allow_plaintext_loopback: bool,
    validation: AppRoleValidationConfig,
    data_plane: DataPlaneConfig,
    #[serde(default = "default_openbao_timeout")]
    timeout_ms: u64,
    #[serde(default = "default_max_lease")]
    max_lease_seconds: u64,
}

fn default_openbao_timeout() -> u64 {
    DEFAULT_OPENBAO_TIMEOUT_MS
}

fn default_max_lease() -> u64 {
    DEFAULT_MAX_LEASE_SECONDS
}

impl OpenBaoProcessConfig {
    fn validate(&self) -> Result<(), KeyCustodyProcessConfigError> {
        self.address()?;
        if self.timeout_ms == 0 {
            return Err(KeyCustodyProcessConfigError::ZeroDuration("openbao.timeout_ms"));
        }
        if self.max_lease_seconds == 0 {
            return Err(KeyCustodyProcessConfigError::ZeroDuration("openbao.max_lease_seconds"));
        }
        if self.namespace.as_ref().is_some_and(|namespace| namespace.is_empty()) {
            return Err(KeyCustodyProcessConfigError::OpenBaoNamespace);
        }
        if self.validation.role_id.trim().is_empty() {
            return Err(KeyCustodyProcessConfigError::OpenBaoRoleId);
        }
        Ok(())
    }

    fn address(&self) -> Result<reqwest::Url, KeyCustodyProcessConfigError> {
        let url = reqwest::Url::parse(&self.address).map_err(|_| KeyCustodyProcessConfigError::OpenBaoAddress)?;
        if !url.username().is_empty() || url.password().is_some() || url.query().is_some() || url.fragment().is_some() {
            return Err(KeyCustodyProcessConfigError::OpenBaoAddress);
        }
        match url.scheme() {
            "https" => Ok(url),
            "http" if self.allow_plaintext_loopback && url_is_loopback(&url) => Ok(url),
            "http" => Err(KeyCustodyProcessConfigError::OpenBaoPlaintext),
            _ => Err(KeyCustodyProcessConfigError::OpenBaoAddress),
        }
    }

    fn resolve(&self, base: &Path) -> Result<ResolvedOpenBao, KeyCustodyProcessConfigError> {
        let address = self.address()?;
        let timeout = Duration::from_millis(self.timeout_ms);
        let max_lease = Duration::from_secs(self.max_lease_seconds);
        let http = self.http_client(base, timeout)?;
        let secret_id_file = base.join(&self.validation.secret_id_file);
        let validation = AppRoleOpenBaoTokenSource::new(
            address,
            self.namespace.clone(),
            self.validation.role_id.clone(),
            &secret_id_file,
            self.validation.token_role.clone(),
            self.validation.token_policy.clone(),
            http,
            Arc::new(SystemFs),
            max_lease,
        )?;
        let jwt_path = base.join(&self.data_plane.workload_jwt_file);
        let jwt = FileJwtAssertion::new(&jwt_path, Arc::new(SystemFs))?;
        let (transport, data_plane) =
            OpenBaoDataPlaneAuth::from_jwt_with_egress(jwt, SystemDnsResolver, PublicEgress, timeout)
                .with_max_lease(max_lease)
                .into_parts();
        if data_plane.scope() != OpenBaoTokenScope::DataPlane {
            return Err(KeyCustodyProcessConfigError::DataPlaneScope);
        }
        Ok(ResolvedOpenBao {
            validation,
            transport,
            data_plane,
        })
    }

    fn http_client(&self, base: &Path, timeout: Duration) -> Result<reqwest::Client, KeyCustodyProcessConfigError> {
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(timeout)
            .connect_timeout(timeout);
        if !self.allow_plaintext_loopback {
            builder = builder.https_only(true);
        }
        if let Some(path) = &self.ca_file {
            let path = base.join(path);
            let certificate = read_file("OpenBao CA", &path)?;
            let certificate = reqwest::Certificate::from_pem(&certificate)
                .map_err(|source| KeyCustodyProcessConfigError::OpenBaoCertificate { path, source })?;
            builder = builder.tls_built_in_root_certs(false).add_root_certificate(certificate);
        }
        if let Some(identity) = &self.client_certificate {
            let certificate_path = base.join(&identity.certificate);
            let key_path = base.join(&identity.private_key);
            let mut pem = read_file("OpenBao client certificate", &certificate_path)?;
            pem.extend_from_slice(&read_file("OpenBao client private key", &key_path)?);
            let identity =
                reqwest::Identity::from_pem(&pem).map_err(|source| KeyCustodyProcessConfigError::OpenBaoIdentity {
                    certificate: certificate_path,
                    private_key: key_path,
                    source,
                })?;
            builder = builder.identity(identity);
        }
        builder.build().map_err(KeyCustodyProcessConfigError::OpenBaoHttpClient)
    }
}

fn url_is_loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|address| address.is_loopback())
    })
}

fn read_file(kind: &'static str, path: &Path) -> Result<Vec<u8>, KeyCustodyProcessConfigError> {
    std::fs::read(path).map_err(|source| KeyCustodyProcessConfigError::File {
        kind,
        path: path.to_path_buf(),
        source,
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppRoleValidationConfig {
    role_id: String,
    secret_id_file: PathBuf,
    token_role: String,
    token_policy: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DataPlaneConfig {
    workload_jwt_file: PathBuf,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenBaoClientCertificate {
    certificate: PathBuf,
    private_key: PathBuf,
}

struct ResolvedProcessConfig {
    nats: NatsConfig,
    storage: KeyCustodyStoreConfig,
    openbao: ResolvedOpenBao,
    projection_interval: Option<Duration>,
    nats_timeout: Duration,
    openbao_timeout: Duration,
    shutdown_timeout: Duration,
}

struct ResolvedOpenBao {
    validation: AppRoleOpenBaoTokenSource,
    transport: OpenBaoRegistrationTransport<SystemDnsResolver>,
    data_plane: OpenBaoRegistrationTokenSource<
        JwtWorkloadCredential<FileJwtAssertion>,
        OpenBaoRegistrationTransport<SystemDnsResolver>,
    >,
}

/// Managed standalone Key Custody process.
pub struct KeyCustodyProcess;

impl KeyCustodyProcess {
    /// Starts the process and returns only after shutdown or a fatal serving
    /// error. `shutdown` is the supervisor's cancellation input.
    pub async fn run(
        config: KeyCustodyProcessConfig,
        ready_file: Option<PathBuf>,
        shutdown: CancellationToken,
    ) -> Result<(), KeyCustodyProcessError> {
        let config = config.resolve()?;
        let nats_timeout = config.nats_timeout;
        let openbao_timeout = config.openbao_timeout;
        let projection_interval = config.projection_interval;
        let shutdown_timeout = config.shutdown_timeout;
        config.openbao.validation.preflight().await?;
        let client = trogon_nats::connect(&config.nats, nats_timeout).await?;
        let jetstream = jetstream::new(client.clone());
        let assembly = crate::KeyCustodyAssembly::open_with_scoped_tokens(
            jetstream,
            config.storage,
            config.openbao.transport,
            config.openbao.validation,
            config.openbao.data_plane,
            openbao_timeout,
        )
        .await?;
        let applied = assembly.catch_up_projection().await?;
        tracing::info!(
            registration_events_applied = applied,
            "Key Custody protected stores and projection are ready"
        );
        let readiness = ReadinessFile::write(ready_file.as_deref())?;
        let result = supervise(&assembly, projection_interval, shutdown).await;
        drop(readiness);
        let drain = tokio::time::timeout(shutdown_timeout, client.drain()).await;
        result?;
        match drain {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(KeyCustodyProcessError::Drain(error.to_string())),
            Err(_) => Err(KeyCustodyProcessError::DrainTimeout),
        }
    }
}

async fn supervise(
    assembly: &crate::KeyCustodyAssembly<
        OpenBaoRegistrationTransport<SystemDnsResolver>,
        AppRoleOpenBaoTokenSource,
        OpenBaoRegistrationTokenSource<
            JwtWorkloadCredential<FileJwtAssertion>,
            OpenBaoRegistrationTransport<SystemDnsResolver>,
        >,
    >,
    projection_interval: Option<Duration>,
    shutdown: CancellationToken,
) -> Result<(), KeyCustodyProcessError> {
    let Some(period) = projection_interval else {
        shutdown.cancelled().await;
        return Ok(());
    };
    let mut ticker = tokio::time::interval_at(Instant::now() + period, period);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            _ = ticker.tick() => {
                let applied = assembly.catch_up_projection().await?;
                tracing::debug!(registration_events_applied = applied, "Key Custody projection catch-up completed");
            }
        }
    }
}

struct ReadinessFile {
    path: Option<PathBuf>,
}

/// What the readiness file tells a supervisor about the process that wrote it.
#[derive(Serialize)]
struct ReadinessReceipt {
    schema: &'static str,
    pid: u32,
    registration_stream: &'static str,
    default_key_stream: &'static str,
}

impl ReadinessFile {
    fn write(path: Option<&Path>) -> Result<Self, KeyCustodyProcessError> {
        let Some(path) = path else {
            return Ok(Self { path: None });
        };
        let receipt = ReadinessReceipt {
            schema: READINESS_SCHEMA,
            pid: std::process::id(),
            registration_stream: crate::KEY_CUSTODY_STREAM,
            default_key_stream: crate::default_key::KEY_CUSTODY_DEFAULT_KEY_STREAM,
        };
        let bytes = serde_json::to_vec(&receipt).map_err(KeyCustodyProcessError::ReadinessEncode)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options
            .open(path)
            .map_err(|source| KeyCustodyProcessError::ReadinessFile {
                path: path.to_path_buf(),
                source,
            })?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|source| KeyCustodyProcessError::ReadinessFile {
                path: path.to_path_buf(),
                source,
            })?;
        Ok(Self {
            path: Some(path.to_path_buf()),
        })
    }
}

impl Drop for ReadinessFile {
    fn drop(&mut self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KeyCustodyProcessConfigError {
    #[error("failed to read Key Custody configuration {}: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("invalid Key Custody configuration under {}: {source}", path.display())]
    Json { path: PathBuf, source: serde_json::Error },
    #[error("unsupported Key Custody configuration version {actual}, expected {expected}")]
    Version { actual: u32, expected: u32 },
    #[error("{0} must be positive")]
    ZeroDuration(&'static str),
    #[error("NATS servers must be present")]
    NatsServers,
    #[error("NATS servers must be valid URLs without inline credentials")]
    NatsServer,
    #[error("plaintext NATS transport requires loopback socket addresses")]
    PlaintextNatsNotLoopback,
    #[error("the NATS client certificate and private key must both be present")]
    NatsClientCertificate,
    #[error("the NATS username must not be empty or contain control characters")]
    NatsUsername,
    #[error("failed to read the {kind} file {}: {source}", path.display())]
    SecretFile {
        kind: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    #[error("the {kind} file {} is empty", path.display())]
    EmptySecretFile { kind: &'static str, path: PathBuf },
    #[error("Key Custody bucket names must be nonempty and contain no control characters")]
    StoreBucket,
    #[error("Key Custody bucket name '{0}' is assigned to more than one store")]
    DuplicateStoreBucket(String),
    #[error("the OpenBao address must be an absolute HTTPS URL without user information, query, or fragment")]
    OpenBaoAddress,
    #[error("plaintext OpenBao is allowed only for an explicitly enabled loopback address")]
    OpenBaoPlaintext,
    #[error("the OpenBao namespace must not be empty")]
    OpenBaoNamespace,
    #[error("the OpenBao AppRole role id must not be empty")]
    OpenBaoRoleId,
    #[error("failed to read the {kind} file {}: {source}", path.display())]
    File {
        kind: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    #[error("the OpenBao CA file {} is invalid: {source}", path.display())]
    OpenBaoCertificate { path: PathBuf, source: reqwest::Error },
    #[error("the OpenBao client identity {} and {} are invalid: {source}", certificate.display(), private_key.display())]
    OpenBaoIdentity {
        certificate: PathBuf,
        private_key: PathBuf,
        source: reqwest::Error,
    },
    #[error("failed to build the OpenBao HTTP client: {0}")]
    OpenBaoHttpClient(reqwest::Error),
    #[error("the OpenBao data-plane token source has the wrong scope")]
    DataPlaneScope,
    #[error(transparent)]
    ValidationAuthority(#[from] AppRoleOpenBaoTokenSourceError),
    #[error(transparent)]
    DataPlaneJwt(#[from] FileJwtAssertionError),
}

#[derive(Debug, thiserror::Error)]
pub enum KeyCustodyProcessError {
    #[error(transparent)]
    Config(#[from] KeyCustodyProcessConfigError),
    #[error("OpenBao validation authority preflight failed: {0}")]
    ValidationAuthority(#[from] AppRoleOpenBaoTokenSourceError),
    #[error("NATS connection failed: {0}")]
    Nats(#[from] ConnectError),
    #[error(transparent)]
    Assembly(#[from] ScopedKeyCustodyAssemblyError),
    #[error(transparent)]
    Projection(#[from] ProjectionCatchUpError),
    #[error("failed to encode the readiness receipt: {0}")]
    ReadinessEncode(serde_json::Error),
    #[error("failed to write the readiness receipt {}: {source}", path.display())]
    ReadinessFile { path: PathBuf, source: io::Error },
    #[error("failed to drain NATS: {0}")]
    Drain(String),
    #[error("NATS did not drain within the configured shutdown timeout")]
    DrainTimeout,
}
