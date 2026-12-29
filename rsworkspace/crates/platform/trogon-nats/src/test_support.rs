//! Shared NATS infrastructure for integration tests.

#![allow(
    clippy::disallowed_methods,
    reason = "test support drives the daemon directly, outside the sandbox's deadlines"
)]

mod configured_fixture;
mod configured_fixture_startup_error;
mod configured_fixture_startup_stage_error;
mod container_removal;
mod container_start_error;
mod failed_start;
mod lifeline;
mod network;
mod published_port;
#[cfg(test)]
mod stalled_engine;
mod start_retries;
mod subscription_barrier;
mod tls_cluster;

pub use configured_fixture::{ConfiguredFixtureError, ConfiguredFixtureOwnership};
pub use configured_fixture_startup_error::ConfiguredFixtureStartupError;
pub use configured_fixture_startup_stage_error::ConfiguredFixtureStartupStageError;
pub use container_removal::{container_exists, kill_then_remove};
pub use container_start_error::ContainerStartError;

pub use lifeline::{process_lifeline, process_lifeline_label, start_tied};
pub use published_port::published_port;
pub use subscription_barrier::{ConfirmSubscribedError, confirm_subscribed};
pub use tls_cluster::TlsJetStreamCluster;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair,
};
use tempfile::TempDir;
use testcontainers_modules::nats::{Nats, NatsServerCmd};
use testcontainers_modules::testcontainers::{
    ContainerAsync, ContainerRequest, Image, ImageExt, TestcontainersError,
    bollard::errors::Error as BollardError,
    core::{IntoContainerPort, client::ClientError, error::WaitContainerError},
    runners::AsyncRunner,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use trogon_std::env::SystemEnv;

use crate::auth::{NatsAuth, NatsConfig};
use crate::connect::build_options;
use crate::telemetry::fixture_diagnostics::FixtureDiagnostics;
use crate::tls::NatsTls;
use start_retries::StartRetries;

const NATS_IMAGE_TAG: &str = "2.14.2-alpine";
const ATOMIC_BATCH_NATS_IMAGE_TAG: &str = "2.14.2";
const NATS_CLIENT_PORT: u16 = 4222;
const NATS_MONITORING_PORT: u16 = 8222;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a container gets to start and report ready, replacing testcontainers' unstated 60 s default. A healthy
/// start takes about a second, so the budget costs nothing on success; it is the slowest start seen on a loaded
/// shared host (82 to 147 s at load ~57, trogonai#3303) plus margin.
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(240);
/// How long a started container gets to publish its port and greet a client; it follows the container being ready,
/// so it stays short.
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const READY_POLL: Duration = Duration::from_millis(50);
const GREETING: &[u8; 5] = b"INFO ";
const SERVER_NAMES: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
const SERVER_CERT: &str = "/tls/server-cert.pem";
const SERVER_KEY: &str = "/tls/server-key.pem";
const SERVER_CLIENT_CA: &str = "/tls/client-ca.pem";
const CA_FILE: &str = "ca.pem";
const CLIENT_CERT_FILE: &str = "client-cert.pem";
const CLIENT_KEY_FILE: &str = "client-key.pem";

fn image(command: impl IntoIterator<Item = impl Into<String>>) -> ContainerRequest<Nats> {
    Nats::default().with_tag(NATS_IMAGE_TAG).with_cmd(command)
}

/// The pinned NATS image, started and reachable, without saying which server
/// features the test needs. Every public server wraps one of these so the
/// image tag, the published port, and the connect timeout are decided once.
struct TestServer {
    container: ContainerAsync<Nats>,
    _network: Option<Arc<network::TestNetwork>>,
    address: String,
    diagnostics: Option<FixtureDiagnostics>,
    admin_auth: NatsAuth,
    configured: Option<configured_fixture::ConfiguredFixture>,
}

impl TestServer {
    #[cfg(test)]
    async fn start(request: ContainerRequest<Nats>) -> Self {
        let request = std::sync::Mutex::new(Some(request));
        Self::start_attempting(StartRetries::none(), true, || {
            request
                .lock()
                .expect("the single attempt's request lock is not poisoned")
                .take()
                .expect("a single attempt builds one request")
        })
        .await
    }

    /// Starts the server from the request `build` makes, building another and trying again, a bounded number of
    /// times, when Docker answers the create or start with a server error. The daemon of a loaded CI host does
    /// that now and then.
    async fn start_retrying(build: impl Fn() -> ContainerRequest<Nats>) -> Self {
        Self::start_attempting(StartRetries::any_server_error(), true, build).await
    }

    /// [`Self::start_retrying`] for a container that is stopped and started again, which Docker must not remove
    /// when it stops.
    async fn start_retrying_restartable(build: impl Fn() -> ContainerRequest<Nats>) -> Self {
        Self::start_attempting(StartRetries::any_server_error(), false, build).await
    }

    /// The attempt loop behind every start. What a failed attempt left in Docker is removed before the next
    /// attempt or the panic (see [`failed_start`]), and `retries` bounds the attempts.
    /// Every container goes with the test process, however it ends: see [`lifeline`].
    async fn start_attempting(
        mut retries: StartRetries,
        remove_on_exit: bool,
        build: impl Fn() -> ContainerRequest<Nats>,
    ) -> Self {
        let mut network = None;
        loop {
            let request = build();
            let diagnostics = FixtureDiagnostics::for_request(&request);
            let ensured = match request.network() {
                Some(name) => network::ensure(name).await,
                None => Ok(None),
            };
            let started = match ensured {
                Ok(attempt_network) => {
                    network = attempt_network;
                    // A fixture that keeps failure evidence reads it from the container after it exits, so Docker
                    // must not remove that one on its own.
                    let request = lifeline::tie(request, remove_on_exit && diagnostics.is_none()).await;
                    let evidence = diagnostics.as_ref();
                    failed_start::start_or_remove(request, |request| async move {
                        match evidence {
                            Some(evidence) => evidence.try_start(request).await,
                            None => request.start().await,
                        }
                    })
                    .await
                }
                Err(error) => Err(error),
            };
            let error = match started {
                Ok(container) => return Self::reachable(container, diagnostics, network).await,
                Err(error) => error,
            };
            let attempts = retries.attempts();
            if let Some(pause) = retries.retry_after(&error) {
                eprintln!("start NATS testcontainer attempt {attempts} met a Docker server error; retrying");
                tokio::time::sleep(pause).await;
                continue;
            }
            let message = start_failure("start NATS testcontainer", attempts, &error);
            match diagnostics {
                Some(_) => panic!("{message}; retained diagnostics follow"),
                None => panic!("{message}"),
            }
        }
    }

    async fn reachable(
        container: ContainerAsync<Nats>,
        diagnostics: Option<FixtureDiagnostics>,
        network: Option<Arc<network::TestNetwork>>,
    ) -> Self {
        let address = published_address(&container, NATS_CLIENT_PORT).await;
        wait_until_greeted(&address).await;

        Self {
            container,
            _network: network,
            address,
            diagnostics,
            admin_auth: NatsAuth::None,
            configured: None,
        }
    }

    async fn client(&self) -> async_nats::Client {
        let config = NatsConfig::new(vec![self.address.clone()], self.admin_auth.clone()).with_tls(NatsTls::Disabled);
        build_options(&config, &SystemEnv)
            .await
            .expect("build NATS testcontainer client options")
            .connection_timeout(CONNECT_TIMEOUT)
            .connect(&self.address)
            .await
            .expect("connect to NATS testcontainer")
    }
}

/// What a failed container start says. testcontainers reports a start that outlasts its budget as the bare
/// "container startup timeout", which reads like a product failure; say it is the fixture's own budget instead.
fn start_failure(what: &str, attempts: u32, error: &TestcontainersError) -> String {
    let what = format!("{what} (attempts made: {attempts})");
    match error {
        TestcontainersError::WaitContainer(WaitContainerError::StartupTimeout) => format!(
            "{what}: container startup timed out after {}s; the host or its container engine is overloaded, not a \
             product failure",
            START_TIMEOUT.as_secs()
        ),
        error if out_of_networks(error) => format!(
            "{what}: container engine out of networks: {error}; remove unused networks on the host or wait for \
             other runs to finish"
        ),
        error => format!("{what}: {error}"),
    }
}

/// Docker reports this when every address in its default pools is assigned, usually to leftover test networks on a
/// shared host.
fn out_of_networks(error: &TestcontainersError) -> bool {
    let TestcontainersError::Client(client) = error else {
        return false;
    };
    let source = match client {
        ClientError::CreateNetwork(source)
        | ClientError::CreateContainer(source)
        | ClientError::StartContainer(source) => source,
        _ => return false,
    };
    matches!(
        source,
        BollardError::DockerResponseServerError { message, .. }
            if message.contains("all predefined address pools have been fully subnetted")
    )
}

/// testcontainers registers every started container with a process-wide `conquer_once::Lazy` watchdog.
/// `conquer-once` 0.4.0 `Lazy::deref` has a check-then-act race: a thread that sees the cell uninitialized
/// while another thread finishes initializing it hits `unreachable!()`. Tests in one binary start their
/// first containers concurrently, so the first start runs alone and later starts run freely once the
/// watchdog exists. A failed start may not have registered the watchdog, so the gate stays closed until one
/// succeeds.
pub(crate) async fn first_start_gate<T, E>(start: impl std::future::Future<Output = Result<T, E>>) -> Result<T, E> {
    static WATCHDOG_READY: tokio::sync::Mutex<bool> = tokio::sync::Mutex::const_new(false);
    let mut ready = WATCHDOG_READY.lock().await;
    if *ready {
        drop(ready);
        return start.await;
    }
    let started = start.await;
    if started.is_ok() {
        *ready = true;
    }
    started
}

/// Waits until a started NATS fixture's published port reaches the server.
///
/// A container can report ready before its published port forwarder reaches the server, so a client that connects
/// right after [`published_port`] can be refused. Waiting for the server's `INFO` greeting proves the port reaches
/// the server before the client opens its connection.
pub async fn wait_until_nats_ready(address: impl AsRef<str>) {
    let host_port =
        nats_probe_address(address.as_ref()).unwrap_or_else(|| panic!("invalid NATS address for readiness probe"));
    wait_until_greeted(&host_port).await;
}

/// Waits until a started NATS fixture's published port reaches the server, then connects with the caller's
/// `async_nats` client.
///
/// This is a macro because `trogon-nats` and its callers can link different `async-nats` versions, so a client
/// returned from this crate could not be used by them; the expansion uses the caller's `async_nats`.
#[macro_export]
macro_rules! connect_nats_when_ready {
    ($address:expr) => {{
        let __address = $address;
        $crate::test_support::wait_until_nats_ready(&__address).await;
        async_nats::connect(__address).await
    }};
}

pub use crate::connect_nats_when_ready;

/// Converts the address forms accepted by `async_nats` into a credential-free TCP endpoint for the greeting probe.
fn nats_probe_address(address: &str) -> Option<String> {
    let parsed = address.parse::<async_nats::ServerAddr>().ok()?;
    let host = parsed.host();
    if host.is_empty() {
        return None;
    }
    let port = parsed.port();
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    Some(format!("{host}:{port}"))
}

/// The `host:port` the host reaches `container_port` of the container on.
async fn published_address<I: Image>(container: &ContainerAsync<I>, container_port: u16) -> String {
    let host = container.get_host().await.expect("get NATS testcontainer host");
    let port = published_port(container, container_port).await;
    format!("{host}:{port}")
}

/// Docker can publish the port before its forwarder reaches the server, so a
/// client that connects right after start can be refused. A NATS server greets
/// every connection with `INFO` before TLS or authentication, so the greeting
/// proves readiness for every fixture without knowing what the server enforces.
async fn wait_until_greeted(address: &str) {
    tokio::time::timeout(READY_TIMEOUT, async {
        while !greets(address).await {
            tokio::time::sleep(READY_POLL).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "NATS testcontainer startup timed out: {address} sent no INFO greeting within {}s; the host or its \
             container port forwarder is overloaded, not a product failure",
            READY_TIMEOUT.as_secs()
        )
    });
}

async fn greets(address: &str) -> bool {
    let greeting = async {
        let mut stream = TcpStream::connect(address).await.ok()?;
        let mut greeting = [0; GREETING.len()];
        stream.read_exact(&mut greeting).await.ok()?;
        Some(greeting)
    };
    matches!(tokio::time::timeout(CONNECT_TIMEOUT, greeting).await, Ok(Some(greeting)) if &greeting == GREETING)
}

fn free_loopback_port() -> u16 {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|listener| listener.local_addr())
        .expect("pick a free host port")
        .port()
}

/// An isolated NATS server with JetStream enabled.
pub struct JetStreamTestServer(TestServer);

impl JetStreamTestServer {
    /// Requires a fresh process, its first testcontainers use, and an explicit local Unix Docker socket.
    pub async fn start_configured(
        configuration: &str,
        environment: Vec<(String, trogon_std::secret_string::SecretString)>,
        admin_auth: NatsAuth,
        fixture_name: &str,
    ) -> Result<Self, ConfiguredFixtureError> {
        configured_fixture::start(configuration, environment, admin_auth, fixture_name)
            .await
            .map(Self)
    }

    pub async fn configured_ownership(&self) -> Result<Option<ConfiguredFixtureOwnership>, ConfiguredFixtureError> {
        match &self.0.configured {
            Some(configured) => configured_fixture::ownership(&self.0.container, configured)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    /// The mapped host and port for clients that manage their own connections.
    /// The server does not speak TLS, so a configuration that connects here
    /// has to disable it.
    pub fn address(&self) -> &str {
        &self.0.address
    }

    /// Starts the pinned NATS image and waits until it accepts client connections.
    pub async fn start() -> Self {
        Self(TestServer::start_retrying(|| image(&NatsServerCmd::default().with_jetstream())).await)
    }

    /// Starts an isolated server that supports guarded atomic event batches.
    pub async fn start_with_atomic_batches() -> Self {
        Self(
            TestServer::start_retrying(|| {
                Nats::default()
                    .with_tag(ATOMIC_BATCH_NATS_IMAGE_TAG)
                    .with_cmd(&NatsServerCmd::default().with_jetstream())
            })
            .await,
        )
    }

    /// Starts the isolated server on an existing Docker network.
    pub async fn start_on_network(network: &str) -> Self {
        Self(
            TestServer::start_retrying(|| image(&NatsServerCmd::default().with_jetstream()).with_network(network))
                .await,
        )
    }

    /// Connects to the isolated server and returns its JetStream context.
    pub async fn jetstream(&self) -> jetstream::Context {
        jetstream::new(self.client().await)
    }

    /// A raw connection to the isolated server, for tests that need a context
    /// built some other way (a non-default API prefix, a domain).
    pub async fn client(&self) -> async_nats::Client {
        self.0.client().await
    }

    /// Collects bounded, selected evidence from this plain fixture before it is dropped.
    pub async fn failure_diagnostics(&self) -> String {
        self.0
            .diagnostics
            .as_ref()
            .expect("plain JetStream fixture diagnostics")
            .capture(&self.0.container)
            .await
    }
}

#[cfg(test)]
mod tests;

/// An isolated NATS server with only core NATS, for bindings that live on
/// request/reply and NATS Services rather than on streams.
///
/// JetStream is left off deliberately: a test that never opens a stream should
/// not be able to pass by accidentally depending on one.
pub struct CoreTestServer(TestServer);

impl CoreTestServer {
    /// Starts the pinned NATS image and waits until it accepts client connections.
    pub async fn start() -> Self {
        Self(TestServer::start_retrying(|| image(&NatsServerCmd::default())).await)
    }

    /// Starts an isolated server with account and permission boundaries supplied by the test.
    pub async fn start_with_config(config: &str) -> Self {
        Self(
            TestServer::start_retrying(|| {
                image(["--config", "/etc/nats/test.conf"])
                    .with_copy_to("/etc/nats/test.conf", config.as_bytes().to_vec())
            })
            .await,
        )
    }

    /// Starts the pinned NATS image so it turns away every client that does not
    /// present `token`.
    pub async fn start_requiring_token(token: &str) -> Self {
        Self(TestServer::start_retrying(|| image(["--auth", token])).await)
    }

    /// The `host:port` this server is reachable on, for tests that connect
    /// through their own configuration rather than a raw client. The server
    /// does not speak TLS, so that configuration has to disable it.
    pub fn address(&self) -> &str {
        &self.0.address
    }
}

/// A NATS server that runs a configuration the test wrote, along with the files that configuration names.
///
/// What it enforces is up to the test, so it hands out an address rather than a client.
pub struct ConfigFileTestServer(TestServer);

impl ConfigFileTestServer {
    /// Starts the pinned NATS image on `config` and waits until it accepts client connections. Each file is
    /// copied to its absolute path in the container, so nothing is mounted from the host; the configuration
    /// itself is in `/etc/nats`, which its relative `include`s start from.
    pub async fn start(config: &str, files: &[(&str, &[u8])]) -> Self {
        Self(
            TestServer::start_retrying(|| {
                files.iter().fold(
                    image(["--config", "/etc/nats/test.conf"])
                        .with_copy_to("/etc/nats/test.conf", config.as_bytes().to_vec()),
                    |request, (path, contents)| request.with_copy_to(*path, contents.to_vec()),
                )
            })
            .await,
        )
    }

    /// The `host:port` this server is reachable on.
    pub fn address(&self) -> &str {
        &self.0.address
    }

    /// The `host:port` of the HTTP monitoring endpoint, for a configuration that sets `http: 8222`.
    pub async fn monitoring_address(&self) -> String {
        published_address(&self.0.container, NATS_MONITORING_PORT).await
    }
}

/// A NATS server that a test can stop and start again, to see what its
/// clients do while the server is gone and after it is back.
///
/// The server is published on a host port chosen once, so it comes back on the
/// same address and clients reconnect on their own, as they would to a
/// restarted production server.
pub struct RestartableTestServer(TestServer);

impl RestartableTestServer {
    /// Starts the pinned NATS image and waits until it accepts client connections.
    pub async fn start() -> Self {
        Self::start_with(NatsServerCmd::default()).await
    }

    /// Starts the pinned NATS image with JetStream on. Its store lives in the
    /// container, so what the streams held is still there after
    /// [`Self::restart`], as on a production server that restarted.
    pub async fn start_with_jetstream() -> Self {
        Self::start_with(NatsServerCmd::default().with_jetstream()).await
    }

    async fn start_with(command: NatsServerCmd) -> Self {
        // Docker reassigns a dynamic port on every restart, so the port is chosen here, once per start attempt:
        // a retry after a port conflict (another process took the port between the probe and Docker's bind)
        // picks a fresh one, and the mapping that finally starts is the one every restart keeps.
        Self(
            TestServer::start_retrying_restartable(|| {
                image(&command)
                    .with_mapped_port(free_loopback_port(), NATS_CLIENT_PORT.tcp())
                    // An unauthenticated test broker has no business on the host's other interfaces.
                    .with_host_config_modifier(|host| {
                        for mapping in host
                            .port_bindings
                            .as_mut()
                            .into_iter()
                            .flat_map(|bindings| bindings.values_mut().flatten().flatten())
                        {
                            mapping.host_ip = Some("127.0.0.1".to_owned());
                        }
                    })
            })
            .await,
        )
    }

    /// The `host:port` this server is reachable on, across restarts.
    pub fn address(&self) -> &str {
        &self.0.address
    }

    /// Stops the server at once; its clients see the connection drop.
    pub async fn stop(&self) {
        self.0
            .container
            .stop_with_timeout(Some(0))
            .await
            .expect("stop NATS testcontainer");
    }

    /// Starts the stopped server again and waits until it accepts client
    /// connections. Clients still have to reconnect, on their own schedule.
    pub async fn restart(&self) {
        self.0.container.start().await.expect("restart NATS testcontainer");
        wait_until_greeted(&self.0.address).await;
    }
}

/// A certificate and its private key, PEM encoded.
struct IssuedCertificate {
    cert: String,
    key: String,
}

impl IssuedCertificate {
    fn signed_by(mut params: CertificateParams, common_name: &str, ca: &Issuer<'_, KeyPair>) -> Self {
        params.distinguished_name.push(DnType::CommonName, common_name);
        let key = KeyPair::generate().expect("generate a test key");
        let cert = params.signed_by(&key, ca).expect("issue a test certificate");

        Self {
            cert: cert.pem(),
            key: key.serialize_pem(),
        }
    }
}

/// A CA generated for one server, with the certificates it issued to that
/// server and to a client, so no key outlives the test that made it.
struct TestCertificates {
    ca: String,
    server: IssuedCertificate,
    client: IssuedCertificate,
}

impl TestCertificates {
    fn generate() -> Self {
        let mut ca = CertificateParams::default();
        ca.distinguished_name.push(DnType::CommonName, "trogon-nats test CA");
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = CertifiedIssuer::self_signed(ca, KeyPair::generate().expect("generate the test CA key"))
            .expect("self-sign the test CA");

        let mut server = CertificateParams::new(SERVER_NAMES.map(String::from)).expect("name the test server");
        server.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        let mut client = CertificateParams::default();
        client.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];

        Self {
            ca: ca.pem(),
            server: IssuedCertificate::signed_by(server, "trogon-nats test server", &ca),
            client: IssuedCertificate::signed_by(client, "trogon-nats test client", &ca),
        }
    }
}

/// Whether a [`TlsTestServer`] asks clients for a certificate.
#[derive(Clone, Copy)]
enum ClientCertificates {
    NotRequested,
    Required,
}

impl ClientCertificates {
    fn server_flags(self) -> &'static [&'static str] {
        match self {
            Self::NotRequested => &["--tls"],
            Self::Required => &["--tlsverify", "--tlscacert", SERVER_CLIENT_CA],
        }
    }
}

/// An isolated NATS server that only accepts TLS, with a CA generated
/// for it alone.
///
/// The CA and a client certificate it issued are written to a temporary
/// directory that lives as long as the server, so a test points `NATS_CA`,
/// `NATS_CERT`, and `NATS_KEY` at files the way a deployment does.
pub struct TlsTestServer {
    server: TestServer,
    files: TempDir,
}

impl TlsTestServer {
    /// Starts a server that proves its identity to clients but asks none of
    /// them for a certificate.
    pub async fn start() -> Self {
        Self::start_with(ClientCertificates::NotRequested, &[]).await
    }

    /// Starts a server that turns away every client without a certificate
    /// issued by its CA.
    pub async fn start_verifying_clients() -> Self {
        Self::start_with(ClientCertificates::Required, &[]).await
    }

    /// Starts JetStream behind the same verified-client TLS boundary.
    pub async fn start_jetstream_verifying_clients() -> Self {
        Self::start_with(ClientCertificates::Required, &["--jetstream"]).await
    }

    async fn start_with(clients: ClientCertificates, extra_flags: &[&str]) -> Self {
        Self::start_configured(clients, extra_flags, None).await
    }

    /// Test-only configuration for authenticated atomic JetStream fixtures. TLS remains mandatory.
    pub async fn start_with_configuration(configuration: &str) -> Self {
        Self::start_configured(ClientCertificates::NotRequested, &[], Some(configuration)).await
    }

    pub async fn connect_options(
        &self,
        auth: crate::NatsAuth,
    ) -> Result<async_nats::ConnectOptions, crate::ConnectError> {
        trogon_std::tls::install_default_crypto_provider();
        let config = NatsConfig::new(vec![self.address().to_owned()], auth).with_tls(NatsTls::Enabled {
            ca: Some(crate::Location::Path(self.ca())),
            client_cert: None,
        });
        build_options(&config, &SystemEnv).await
    }

    async fn start_configured(clients: ClientCertificates, extra_flags: &[&str], configuration: Option<&str>) -> Self {
        Self::start_shaped(clients, extra_flags, configuration, |request| request).await
    }

    /// [`Self::start_configured`] with `shape` applied to the request of every attempt, which is how a test makes
    /// an attempt fail.
    async fn start_shaped(
        clients: ClientCertificates,
        extra_flags: &[&str],
        configuration: Option<&str>,
        shape: impl Fn(ContainerRequest<Nats>) -> ContainerRequest<Nats>,
    ) -> Self {
        let certificates = TestCertificates::generate();
        let files = tempfile::tempdir().expect("create a directory for TLS test files");
        for (name, pem) in [
            (CA_FILE, &certificates.ca),
            (CLIENT_CERT_FILE, &certificates.client.cert),
            (CLIENT_KEY_FILE, &certificates.client.key),
        ] {
            std::fs::write(files.path().join(name), pem).expect("write a TLS test file");
        }

        let mut command = vec!["--tlscert", SERVER_CERT, "--tlskey", SERVER_KEY];
        command.extend(clients.server_flags());
        command.extend(extra_flags.iter().copied());
        // Every attempt builds its own request, as `start_retrying` takes a closure, so the certificate bytes it
        // copies in are cloned for each one.
        let build = || {
            let request = match configuration {
                None => image(command.clone()),
                Some(configuration) => {
                    let configuration =
                        format!("{configuration}\ntls {{cert_file: \"{SERVER_CERT}\", key_file: \"{SERVER_KEY}\"}}\n");
                    Nats::default()
                        .with_tag(ATOMIC_BATCH_NATS_IMAGE_TAG)
                        .with_cmd(["--config", "/tls/server.conf"])
                        .with_copy_to("/tls/server.conf", configuration.into_bytes())
                }
            };
            shape(request)
                .with_copy_to(SERVER_CERT, certificates.server.cert.clone().into_bytes())
                .with_copy_to(SERVER_KEY, certificates.server.key.clone().into_bytes())
                .with_copy_to(SERVER_CLIENT_CA, certificates.ca.clone().into_bytes())
        };

        Self {
            server: TestServer::start_retrying(build).await,
            files,
        }
    }

    /// Suspend this broker without losing the listening address or JetStream
    /// state. Always resume before reporting a timeout to the caller.
    pub async fn stall_until(&self, deadline: std::time::Duration, observed: impl Future<Output = ()>) {
        self.server.container.pause().await.expect("pause TLS broker");
        let result = tokio::time::timeout(deadline, observed).await;
        self.server.container.unpause().await.expect("resume TLS broker");
        result.expect("expected shutdown while the TLS broker was stalled");
    }

    /// The `host:port` this server is reachable on. Its certificate names
    /// `localhost` and the loopback addresses.
    pub fn address(&self) -> &str {
        &self.server.address
    }

    /// The id of the server's container, for a test that checks when it is removed.
    pub fn container_id(&self) -> &str {
        self.server.container.id()
    }

    /// The CA that issued the server and client certificates, for `NATS_CA`.
    pub fn ca(&self) -> PathBuf {
        self.files.path().join(CA_FILE)
    }

    /// A client certificate the CA issued, for `NATS_CERT`.
    pub fn client_cert(&self) -> PathBuf {
        self.files.path().join(CLIENT_CERT_FILE)
    }

    /// The private key of [`client_cert`](Self::client_cert), for `NATS_KEY`.
    pub fn client_key(&self) -> PathBuf {
        self.files.path().join(CLIENT_KEY_FILE)
    }
}
