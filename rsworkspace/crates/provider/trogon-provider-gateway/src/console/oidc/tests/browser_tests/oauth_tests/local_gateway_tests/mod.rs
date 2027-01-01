use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_nats::jetstream;
use buffa::Message as _;
use nkeys::KeyPair;
use rand_core::{OsRng, RngCore as _};
use sha2::{Digest as _, Sha256};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_rustls::rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
use trogon_connector_control::{connection_grants::ConnectionGrantReader, runtime::ConnectorRuntime};
use trogon_connector_relay::{HttpsRelayTransport, RelayConfirmationKey, RelayFetch, RelayFetchClient};
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::{
    session_rpc::MessagesEndpoint,
    settings_rpc::{Caller, SettingsError},
    validation::session::oauth::{GatewayAccount, PersonalProtocol},
};
use trogon_nats::{Location, NKeySeed, NatsAuth, NatsConfig, NatsTls, test_support::TlsTestServer};
use trogon_secrets_client::TenantAccount;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionGrantRef, HttpMethod, InvocationId, ProxyBindingId, connection_owner::Owner,
};
use trogonai_connections_proto::grants::state::v1alpha1::ConnectionGrant;
use zeroize::Zeroizing;

mod authority;
mod claim_tests;
mod delegation;
mod egress;
mod enrollment;
mod inference;
mod issuance;
mod managed_tests;
mod observation_tests;
mod recovery_tests;
mod relay;
mod release;

#[allow(unused_imports)]
pub(crate) use managed_tests::{Managed, Provider, Removal, disconnect_removal, removal};

pub(super) fn now() -> Result<i64, ()> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| ())?
        .as_secs()
        .try_into()
        .map_err(|_| ())
}

use super::managed_broker::{NativeBrokerFixture, durable_secret_ref};
use crate::test_gateway_history::persist;

#[async_trait::async_trait]
pub(crate) trait GatewayIdentity: Send + Sync {
    fn spiffe_id(&self) -> &str;
    fn app_id(&self) -> &str;
    async fn verify(&self, owner: &SubjectPrincipal) -> Result<(), ()>;
}

struct ManagedRoute {
    identity: Arc<dyn GatewayIdentity>,
    until: i64,
    boot: Option<managed_tests::Boot>,
}

pub(super) enum Upstream {
    Simulated,
    ChatGpt,
    Managed(Endpoint),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Endpoint {
    Models,
    Responses,
    Key,
}

impl Endpoint {
    fn grant_id(self, suffix: Option<uuid::Uuid>) -> String {
        let (name, ..) = self.route();
        match suffix {
            Some(id) => format!("{name}-{id}"),
            None => name.into(),
        }
    }

    fn route(self) -> (&'static str, &'static str, HttpMethod, &'static str) {
        match self {
            Self::Models => ("models", "api.openai.com", HttpMethod::Get, "/v1/models"),
            Self::Responses => ("grant", "api.openai.com", HttpMethod::Post, "/v1/responses"),
            Self::Key => ("key", "openrouter.ai", HttpMethod::Get, "/api/v1/key"),
        }
    }
}

pub(crate) async fn bus() -> (TlsTestServer, NatsConfig, async_nats::Client) {
    let mut servers = Vec::with_capacity(1);
    let (nats, client) = bus_in(&mut servers).await;
    (servers.remove(0), nats, client)
}

/// [`bus`] for a caller that decides when the container is removed, also if this panics.
pub(crate) async fn bus_in(servers: &mut Vec<TlsTestServer>) -> (NatsConfig, async_nats::Client) {
    let user = KeyPair::new_user();
    let configuration = format!(
        "jetstream {{store_dir: \"/data\"}}\nauthorization {{users: [{{nkey: \"{}\"}}]}}",
        user.public_key()
    );
    let server = servers.push_mut(TlsTestServer::start_with_configuration(&configuration).await);
    let nats = NatsConfig::new(
        vec![server.address().to_string()],
        NatsAuth::NKey(NKeySeed::parse(&user.seed().unwrap()).unwrap()),
    )
    .with_tls(NatsTls::Enabled {
        ca: Some(Location::Path(server.ca())),
        client_cert: None,
    });
    let client = trogon_provider_gateway::operator::connect_operator(&nats)
        .await
        .unwrap();

    (nats, client)
}

enum Operation {
    Responses,
    Models(Upstream),
    Managed {
        endpoint: Endpoint,
        simulated: bool,
        journal: Arc<relay::Journal>,
        route: ManagedRoute,
    },
}

struct Ready {
    endpoint: Endpoint,
    connections: Arc<ConnectorRuntime>,
    origin: String,
    ca: String,
    seed: Zeroizing<[u8; 32]>,
    grant: ConnectionGrant,
    binding: ProxyBindingId,
    relay: relay::Relay,
    issuance: Option<Arc<issuance::Issuance>>,
}

pub(super) struct LocalGateway {
    pub(super) port: u16,
    pub(super) connections: Arc<ConnectorRuntime>,
    js: jetstream::Context,
    caller: Caller,
    connection_id: String,
    origin: String,
    ca: String,
    seed: Zeroizing<[u8; 32]>,
    digest: [u8; 32],
    _relay: relay::Relay,
    server: Option<JoinHandle<Result<(), SettingsError>>>,
    stop: Option<oneshot::Sender<()>>,
}

async fn setup(
    js: &jetstream::Context,
    tenant: &TenantAccount,
    person: SubjectPrincipal,
    connection_id: &str,
    broker: &NativeBrokerFixture,
    operation: Operation,
) -> Result<Ready, ()> {
    trogon_std::tls::install_default_crypto_provider();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let origin = format!("https://{}", listener.local_addr().unwrap());
    let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let tls = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        )
        .unwrap();
    let additional = matches!(
        operation,
        Operation::Managed {
            endpoint: Endpoint::Responses,
            ..
        }
    );
    let (endpoint, upstream, journal, route) = match operation {
        Operation::Managed {
            endpoint,
            simulated,
            journal,
            route,
        } => (
            endpoint,
            if simulated {
                Upstream::Simulated
            } else {
                Upstream::Managed(endpoint)
            },
            journal,
            Some(route),
        ),
        Operation::Responses => (
            Endpoint::Responses,
            Upstream::Simulated,
            Box::pin(relay::Journal::open(js)).await?,
            None,
        ),
        Operation::Models(upstream) => (
            Endpoint::Models,
            upstream,
            Box::pin(relay::Journal::open(js)).await?,
            None,
        ),
    };
    let mut seed = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let signer = RelayConfirmationKey::from_seed(*seed).map_err(|_| ())?;
    let (connections, grant, owner, issuance) = if let Some(route) = route {
        let create = !route.boot.is_some_and(|boot| boot.resume);
        if route.boot.is_none() && !additional {
            crate::test_gateway_history::provision(js, false).await?;
        }
        route.identity.verify(&person).await?;
        let runtime = connections(js).await?;
        let spec = enrollment::Route {
            person: &person,
            id: connection_id,
            granted_authority: broker.granted_authority(),
            endpoint,
            durable: route.boot.is_some(),
            origin: &origin,
            signer: &signer,
            identity: route.identity.clone(),
        };
        let (connection, grant, claim) = Box::pin(spec.enroll(js, &runtime, broker, create && !additional))
            .await
            .map_err(|_| tracing::warn!(check = "provider enrollment", "Gateway validation failed"))?;
        let owner = connection.owner.as_option().cloned().ok_or(())?;
        egress::verify(
            js,
            grant.terms.proxy_binding.upstream.as_option().ok_or(())?,
            create && !additional,
        )
        .await
        .map_err(|_| tracing::warn!(check = "destination policy", "Gateway validation failed"))?;
        let permissions = Box::pin(delegation::open(
            js,
            tenant,
            &spec,
            runtime.clone(),
            &grant.terms,
            create,
        ))
        .await?;
        let issuance = issuance::Issuance::open(
            js,
            runtime.clone(),
            &spec,
            &grant.terms,
            permissions,
            route.until,
            claim,
        )
        .await?;
        (runtime, grant, owner, Some(Arc::new(issuance)))
    } else {
        let (mut connection, mut grant) =
            trogon_model_access::test_gateway::test_histories(tenant, *seed, PersonalProtocol::Responses);
        connection.id.get_or_insert_default().value = connection_id.into();
        let Some(Owner::Person(owner)) = &mut connection.owner.get_or_insert_default().owner else {
            return Err(());
        };
        owner.principal_id.get_or_insert_default().value = person.principal_id().as_str().into();
        let release = connection.connector_release_ref.get_or_insert_default();
        release
            .resource_parent
            .get_or_insert_default()
            .connector_id
            .get_or_insert_default()
            .value = "test".into();
        release.release_id.get_or_insert_default().value = "one".into();
        let config = connection.configuration.get_or_insert_default();
        config.configuration.get_or_insert_default().connector_release_ref = connection.connector_release_ref.clone();
        config.configuration_bytes = config.configuration.encode_to_vec();
        config.configuration_digest.get_or_insert_default().value =
            Sha256::digest(&config.configuration_bytes).to_vec();
        let terms = grant.terms.get_or_insert_default();
        let reference = terms.connection_ref.get_or_insert_default();
        reference.connection_id = connection.id.clone();
        reference.connector_release_ref = connection.connector_release_ref.clone();
        reference.configuration_digest = config.configuration_digest.clone();
        let (_, host, method, path) = endpoint.route();
        grant.grant_id.get_or_insert_default().value = endpoint.grant_id(None);
        let proxy = terms.proxy_binding.get_or_insert_default();
        proxy.relay_origin = origin.clone();
        proxy.upstream.get_or_insert_default().host = host.into();
        let rule = &mut terms
            .authority_ceiling
            .get_or_insert_default()
            .http_requests
            .get_or_insert_default()
            .rules[0];
        rule.host = proxy.upstream.clone();
        rule.methods = vec![method.into()];
        rule.path_prefix = path.into();
        let owner = connection.owner.as_option().cloned().ok_or(())?;
        let _ = persist(js, connection, grant.clone(), &origin).await;
        broker.grant_pins(None)?.activate(
            endpoint.route().0,
            &grant.grant_id.value,
            grant.terms.expires_at.seconds,
        )?;
        (connections(js).await?, grant, owner, None)
    };
    let terms = grant.terms.as_option().cloned().ok_or(())?;
    let binding = terms.proxy_binding.binding_id.as_option().cloned().ok_or(())?;
    let relay = relay::Setup {
        js,
        journal,
        tenant,
        broker,
        terms,
        upstream,
        signer,
        permissions: issuance.as_ref().map(|i| i.permissions.clone()),
        connections: authority::Connections {
            runtime: connections.clone(),
            owner,
            access: issuance.as_ref().map(|i| i.access.clone()),
        },
    }
    .serve(listener, tls)
    .await?;
    Ok(Ready {
        endpoint,
        connections,
        origin,
        ca: cert.cert.pem(),
        seed,
        grant,
        binding,
        relay,
        issuance,
    })
}

/// Sign just one discovery request. The live fixture never starts the inference endpoint.
pub(super) async fn probe_models(
    js: jetstream::Context,
    tenant: &TenantAccount,
    person: SubjectPrincipal,
    connection_id: &str,
    broker: &NativeBrokerFixture,
    upstream: Upstream,
) -> u16 {
    let ready = setup(&js, tenant, person, connection_id, broker, Operation::Models(upstream))
        .await
        .unwrap();
    ready
        .read(Endpoint::Models, uuid::Uuid::new_v4())
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Recovery {
    Recovered,
    Unavailable,
    Rejected,
    Reconnect,
}

#[derive(Debug)]
pub(crate) enum RequestError {
    Unavailable,
    ReconnectRequired,
    UpstreamUnauthorized(Recovery),
    Rejected(reqwest::StatusCode),
}

impl From<()> for RequestError {
    fn from(_: ()) -> Self {
        Self::Unavailable
    }
}

impl Ready {
    fn reference(&self) -> ConnectionGrantRef {
        ConnectionGrantRef {
            grant_id: self.grant.grant_id.clone(),
            resource_parent: self.grant.resource_parent.clone(),
        }
    }

    // Only discovery and key verification can address the relay directly.
    async fn read(&self, endpoint: Endpoint, invocation: uuid::Uuid) -> Result<reqwest::Response, RequestError> {
        let (_, _, method, path) = endpoint.route();
        if method != HttpMethod::Get || self.endpoint != endpoint || self.grant.grant_id.is_unset() {
            return Err(RequestError::Unavailable);
        }
        let now = now()?;
        let mut request = RelayFetch::get(
            self.reference(),
            self.binding.clone(),
            InvocationId {
                value: invocation.to_string(),
            },
            path,
            now,
            (now + 30).min(self.grant.terms.expires_at.seconds),
        );
        request.content_type = "application/json".into();
        request.headers = vec![("accept".into(), "application/json".into())];
        let signer = RelayFetchClient::new(
            self.origin.clone(),
            RelayConfirmationKey::from_seed(*self.seed).map_err(|_| ())?,
            HttpsRelayTransport::new(Duration::from_secs(30)).map_err(|_| ())?,
        )
        .map_err(|_| ())?;
        let signed = signer.sign(&request).map_err(|_| ())?;
        let http = reqwest::Client::builder()
            .no_proxy()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(self.ca.as_bytes()).map_err(|_| ())?)
            .timeout(Duration::from_secs(90))
            .build()
            .map_err(|_| ())?;
        let mut send = http.get(signed.url());
        for (name, value) in signed.headers() {
            send = send.header(name, value);
        }
        let reply = send.send().await.map_err(|_| ())?;
        let source = reply.headers().get("trogon-connection-response");
        if source.is_some_and(|value| value == "upstream") {
            return Ok(reply);
        }
        Err(RequestError::Unavailable)
    }
}

pub(super) async fn start(
    js: jetstream::Context,
    tenant: &TenantAccount,
    person: SubjectPrincipal,
    connection_id: &str,
    bearer: &str,
    broker: &NativeBrokerFixture,
) -> LocalGateway {
    let Ready {
        connections,
        origin,
        ca,
        seed,
        relay,
        ..
    } = setup(&js, tenant, person.clone(), connection_id, broker, Operation::Responses)
        .await
        .unwrap();
    let mut gateway = LocalGateway {
        port: 0,
        connections,
        js,
        caller: Caller {
            tenant: tenant.clone(),
            person,
        },
        connection_id: connection_id.into(),
        origin,
        ca,
        seed,
        digest: Sha256::digest(bearer.as_bytes()).into(),
        _relay: relay,
        server: None,
        stop: None,
    };
    gateway.launch().await;
    gateway
}

pub(crate) async fn connections(js: &jetstream::Context) -> Result<Arc<ConnectorRuntime>, ()> {
    ConnectorRuntime::new(
        js.clone(),
        js.get_stream("ACCOUNTS").await.map_err(|_| ())?,
        js.get_key_value("ACCOUNTS_SNAPSHOTS").await.map_err(|_| ())?,
        js.get_key_value("PROJECTIONS").await.map_err(|_| ())?,
        "catalog",
        "apps",
        "connections",
    )
    .map(Arc::new)
    .map_err(|_| ())
}

async fn grants(js: &jetstream::Context) -> Result<ConnectionGrantReader, ()> {
    ConnectionGrantReader::new(
        js.clone(),
        js.get_stream("GRANTS").await.map_err(|_| ())?,
        js.get_key_value("GRANT_SNAPSHOTS").await.map_err(|_| ())?,
        "grants",
    )
    .map_err(|_| ())
}

impl LocalGateway {
    async fn launch(&mut self) {
        let grants = grants(&self.js).await.unwrap();
        let mut selection = trogon_model_access::test_gateway::selection();
        selection.protocol = PersonalProtocol::Responses;
        selection.upstream_host = "api.openai.com".into();
        selection.connection = self.connection_id.clone();
        selection.revision = 2;
        selection.relay_origin = self.origin.clone();
        selection.relay_ca_pem = Some(self.ca.clone());
        selection.model = "gpt-6".into();
        let caller = Caller {
            tenant: self.caller.tenant.clone(),
            person: self.caller.person.clone(),
        };
        let account = GatewayAccount::open(selection, &caller, self.seed.clone(), self.connections.clone(), grants)
            .await
            .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, self.port)).await.unwrap();
        self.port = listener.local_addr().unwrap().port();
        let endpoint =
            MessagesEndpoint::new(listener, caller, self.digest, Instant::now() + Duration::from_secs(90)).unwrap();
        let (stop, stopped) = oneshot::channel();
        self.stop = Some(stop);
        self.server = Some(tokio::spawn(async move {
            endpoint
                .serve_standalone(account, async {
                    let _ = stopped.await;
                })
                .await
        }));
    }

    async fn wait(&mut self) -> Result<(), SettingsError> {
        timeout(Duration::from_secs(10), self.server.as_mut().unwrap())
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn restart(&mut self) {
        self.stop.take().unwrap().send(()).unwrap();
        self.wait().await.unwrap();
        self.connections = connections(&self.js).await.unwrap();
        self.launch().await;
    }

    pub(super) async fn wait_for_disconnect(&mut self) {
        assert!(matches!(self.wait().await, Err(SettingsError::Policy)));
        assert!(TcpStream::connect((Ipv4Addr::LOCALHOST, self.port)).await.is_err());
    }
}

impl Drop for LocalGateway {
    fn drop(&mut self) {
        if let Some(server) = &self.server {
            server.abort();
        }
    }
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires Docker for isolated JetStream"]
async fn durable_connection_rejects_missing_foreign_and_disconnected_history() {
    trogon_std::tls::install_default_crypto_provider();
    let (_server, _, client) = bus().await;
    let js = jetstream::new(client);
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let mut seed = Zeroizing::new([0; 32]);
    OsRng.fill_bytes(seed.as_mut());
    let (mut expected, mut grant) =
        trogon_model_access::test_gateway::test_histories(&tenant, *seed, PersonalProtocol::Responses);
    expected.authorization.get_or_insert_default().authorization_generation = 1;
    grant.terms.get_or_insert_default().authorization_generation = 1;
    assert!(crate::test_gateway_history::provision(&js, true).await.is_err());
    crate::test_gateway_history::provision(&js, false).await.unwrap();
    let runtime = connections(&js).await.unwrap();
    assert!(
        enrollment::durable_connection(&runtime, &expected, false, None)
            .await
            .is_err()
    );
    let disconnect = persist(&js, expected.clone(), grant.clone(), "https://127.0.0.1:4443").await;
    crate::test_gateway_history::provision(&js, true).await.unwrap();
    assert!(
        enrollment::durable_connection(&runtime, &expected, false, None)
            .await
            .is_ok()
    );
    assert!(
        enrollment::durable_connection(&runtime, &expected, true, None)
            .await
            .is_err()
    );
    assert!(crate::test_gateway_history::persist_grant(&js, grant).await.is_err());
    let mut changed = expected.clone();
    changed.owner = Default::default();
    assert!(
        enrollment::durable_connection(&runtime, &changed, false, None)
            .await
            .is_err()
    );
    let mut changed = expected.clone();
    changed.authorization.get_or_insert_default().authorization_generation += 1;
    assert!(
        enrollment::durable_connection(&runtime, &changed, false, None)
            .await
            .is_err()
    );
    let mut changed = expected.clone();
    changed.authorization.get_or_insert_default().bindings.clear();
    assert!(
        enrollment::durable_connection(&runtime, &changed, false, None)
            .await
            .is_err()
    );
    disconnect(&js).await;
    assert!(
        enrollment::durable_connection(&runtime, &expected, false, None)
            .await
            .is_err()
    );
    assert!(
        enrollment::durable_connection(&runtime, &expected, true, None)
            .await
            .is_err()
    );
    let mut next = expected;
    next.id.get_or_insert_default().value = "next".into();
    assert!(
        enrollment::durable_connection(&runtime, &next, true, None)
            .await
            .is_ok()
    );
    assert!(
        enrollment::durable_connection(&runtime, &next, false, None)
            .await
            .is_ok()
    );
}
