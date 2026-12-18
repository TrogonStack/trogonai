//! Local gateway broker. Only the scoped executor and the broker's
//! public reply key leave the fixture. The grant enters custody by value.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::io::Write as _;
use std::process::Stdio;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use tempfile::TempDir;

use tokio::process::{Child, Command};
use trogon_secrets_service::chatgpt::{ChatGpt, Grant, Registration};
use trogon_secrets_service::provider_grants::{ProviderAuthorization, ProviderRequestBody};
use zeroize::Zeroizing;

#[path = "managed_identity.rs"]
mod managed_identity;
#[allow(dead_code)]
#[path = "openbao.rs"]
mod openbao_fixture;
const AUTHORIZATION_GENERATION: u64 = 1;
include!("broker_runtime.rs");

const RESOURCE: &str = "https://api.openai.com/v1";
const CHATGPT_ISSUER: &str = "https://auth.openai.com";
const ROUTER_ISSUER: &str = "https://openrouter.ai";
const ROUTER_RESOURCE: &str = "https://openrouter.ai/api/v1/key";
const TOKEN_ENDPOINT: &str = "https://auth.openai.com/api/accounts/oauth/token";

pub(crate) struct NativeBrokerFixture {
    broker: BrokerFixture,
    identity: Option<managed_identity::Identity>,
    isolated: Option<(Child, TempDir)>,
}

#[allow(dead_code)] // Only the Compose demo reopens stores.
pub(crate) struct DurableInputs {
    pub broker: Client,
    pub executor: Client,
    pub restore: Client,
    pub address: String,
    pub admin: Zeroizing<String>,
}

#[allow(dead_code)] // Only the Compose demo reopens stores.
pub(crate) enum DurableAuth {
    ChatGpt(Registration, Option<Grant>),
    /// The host authorized this call for the saved connection and supplied a bounded executor deadline.
    UseChatGpt(Registration, SystemTime),
    OpenRouter(Option<SecretString>),
}

#[allow(dead_code)] // Only the Compose demo reopens stores.
pub(crate) fn durable_secret_ref(connection: &str) -> String {
    let digest = Sha256::new()
        .chain_update(b"console-credential-v1\0")
        .chain_update(connection.as_bytes())
        .finalize();
    URL_SAFE_NO_PAD.encode(digest)
}

#[allow(dead_code)] // Only the Compose demo reopens stores.
fn custody_owner(tenant: &str, registration: Option<&Registration>) -> Result<CredentialOwnerId, ()> {
    let mut hash = Sha256::new()
        .chain_update(b"console-owner-v1\0")
        .chain_update(tenant.as_bytes());
    if let Some(account) = registration {
        hash.update(b"\0chatgpt\0");
        hash.update(account.client_id.as_bytes());
        hash.update([0]);
        hash.update(account.subject_hash.as_bytes());
    } else {
        hash.update(b"\0openrouter");
    }
    CredentialOwnerId::new(URL_SAFE_NO_PAD.encode(hash.finalize())).map_err(|_| ())
}

fn plan_token(mut grant: Grant) -> TokenSetPlaintext {
    // Refresh records OAuth scopes as an ordered set. Use the same encoding
    // before pinning the initial authority in the immutable connection.
    grant.scopes.sort_unstable();
    grant.scopes.dedup();
    TokenSetPlaintext {
        access_token: grant.access,
        refresh_token: Some(grant.refresh),
        token_type: "Bearer".to_owned(),
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::ReportedExpiresAt(Box::new(Timestamp {
                seconds: grant.expires_at,
                ..Default::default()
            }))),
        },
        refresh_token_expires_at: None,
        earliest_refresh_at: grant
            .earliest_refresh_at
            .map(|at| SystemTime::UNIX_EPOCH + Duration::from_secs(at)),
        granted_scope: Some(grant.scopes),
        issuer: CHATGPT_ISSUER.to_owned(),
        resource: Some(RESOURCE.to_owned()),
        bundle_generation: 1,
        operation_id: "initial-op".to_owned(),
        fence: 1,
    }
}

fn router_token(key: SecretString) -> TokenSetPlaintext {
    let expiry = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap() + OPENROUTER_LIFETIME;
    TokenSetPlaintext {
        access_token: key,
        refresh_token: None,
        token_type: "Bearer".to_owned(),
        access_expiry: AccessExpiry {
            evidence: Some(Evidence::DocumentedExpiresAt(Box::new(Timestamp {
                seconds: expiry.as_secs() as i64,
                nanos: expiry.subsec_nanos() as i32,
                ..Default::default()
            }))),
        },
        refresh_token_expires_at: None,
        earliest_refresh_at: None,
        granted_scope: None,
        issuer: ROUTER_ISSUER.to_owned(),
        resource: Some(ROUTER_RESOURCE.to_owned()),
        bundle_generation: 1,
        operation_id: "initial-op".to_owned(),
        fence: 1,
    }
}

impl GrantPins {
    pub(crate) fn clear(&self) -> Result<(), ()> {
        self.routes.lock().map_err(|_| ())?.clear();
        Ok(())
    }

    // Held by the local issuer. Only a fresh model-list invocation on this
    // connection may replace access after an attested provider rejection.
    pub(crate) fn reserve_read(
        &self,
        grant: &str,
        invocation: InvocationId,
        rejected: trogonai_proto::secrets::broker::v1alpha1::ReplaceRejectedAccess,
    ) -> Result<(), ()> {
        let original = &rejected.original_acquisition_ref;
        if original.tenant_id.as_option() != Some(&tenant_node())
            || original.resource_parent.as_option() != Some(&project())
            || original.acquisition_id.sha256.len() != 32
            || matches!(rejected.rejected_credential_generation, 0 | u64::MAX)
            || invocation.value.is_empty()
        {
            return Err(());
        }
        let mut routes = self.routes.lock().map_err(|_| ())?;
        let pin = routes.get_mut(MODELS).filter(|pin| pin.id == grant).ok_or(())?;
        let purpose = AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Replacement(Box::new(rejected))),
        };
        pin.replacement = Some((invocation, purpose));
        Ok(())
    }

    pub(crate) fn prepare_read(&self, request: &mut AcquireCredentialRequest) {
        if let Ok(routes) = self.routes.lock()
            && let Some(pin) = routes.get(MODELS)
            && let Some((invocation, purpose)) = &pin.replacement
            && request.invocation_id.as_option() == Some(invocation)
            && request.r#use == request_for_grant("", &pin.id).r#use
        {
            request.purpose = purpose.clone().into();
        }
    }

    pub(crate) fn activate(&self, name: &'static str, id: &str, expires: i64) -> Result<(), ()> {
        self.install(name, id, expires, None)
    }

    #[allow(dead_code)]
    pub(crate) fn activate_managed(
        &self,
        name: &'static str,
        id: &str,
        expires: i64,
        authority: Arc<dyn LiveGrant>,
    ) -> Result<(), ()> {
        self.install(name, id, expires, Some(authority))
    }

    fn install(
        &self,
        name: &'static str,
        id: &str,
        expires: i64,
        authority: Option<Arc<dyn LiveGrant>>,
    ) -> Result<(), ()> {
        if !self.target.routes().contains(&name) {
            return Err(());
        }
        let expires_at = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(u64::try_from(expires).map_err(|_| ())?))
            .ok_or(())?;
        let mut routes = self.routes.lock().map_err(|_| ())?;
        if expires_at <= SystemTime::now() {
            return Err(());
        }
        if id == name {
            if self.boot.is_some() {
                return Err(());
            }
        } else {
            let (prefix, suffix) = id.split_once('-').ok_or(())?;
            if prefix != name || uuid::Uuid::try_parse(suffix).is_err() {
                return Err(());
            }
        }
        routes.insert(
            name,
            PinnedGrant {
                authority,
                id: id.to_owned(),
                expires_at: Some(expires_at),
                replacement: None,
            },
        );
        Ok(())
    }
}

impl NativeBrokerFixture {
    #[allow(dead_code)]
    pub(crate) fn granted_authority(&self) -> GrantedAuthority {
        self.broker.granted_authority.clone()
    }

    #[allow(dead_code)]
    pub(crate) async fn provider_account(
        &self,
        connection: &trogonai_proto::connections::connections::state::v1alpha1::Connection,
    ) -> Result<trogonai_proto::connections::types::v1alpha1::ProviderAccount, ()> {
        if connection
            .authorization
            .bindings
            .as_slice()
            .first()
            .and_then(|b| b.secret_ref.as_option())
            != Some(&self.broker.secret_ref)
        {
            return Err(());
        }
        self.identity.as_ref().ok_or(())?.account(connection).await
    }

    pub(crate) fn relay_pins(&self) -> GrantPins {
        self.broker.grants.clone()
    }

    pub(crate) fn grant_pins(&self, boot: Option<&str>) -> Result<GrantPins, ()> {
        let pins = &self.broker.grants;
        if pins.boot.as_deref() != boot {
            return Err(());
        }
        Ok(pins.clone())
    }

    #[allow(dead_code)] // Used only by the isolated local Console host.
    pub(crate) fn local_history(&self) -> async_nats::jetstream::Context {
        self.broker.jetstream.clone()
    }

    pub(crate) async fn start(tenant: &str, connection: &str, grant: Grant, provider: ChatGpt) -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let (bao, storage, openbao) = local_openbao().await;
        let registration = grant.registration.clone();
        let identity = managed_identity::Setup {
            address: openbao.address.clone(),
            admin: openbao.admin.clone(),
            tenant: tenant.into(),
            subject: registration.subject_hash.clone(),
            create: true,
        };
        let broker = Box::pin(BrokerFixture::start(
            tenant,
            connection,
            plan_token(grant),
            TokenEndpoint::parse(TOKEN_ENDPOINT).unwrap(),
            Some(registration.client_id.clone()),
            ChatProvider {
                client: provider,
                registration,
            },
            openbao,
        ))
        .await;
        Self {
            broker,
            identity: identity.open().await.expect("open isolated account identity"),
            isolated: Some((bao, storage)),
        }
    }

    pub(crate) async fn start_openrouter(tenant: &str, connection: &str, key: SecretString) -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let (bao, storage, openbao) = local_openbao().await;
        let broker = Box::pin(BrokerFixture::start(
            tenant,
            connection,
            router_token(key),
            None,
            None,
            NoRefresh,
            openbao,
        ))
        .await;
        Self {
            broker,
            identity: None,
            isolated: Some((bao, storage)),
        }
    }

    #[allow(dead_code)] // Only the Compose demo reopens stores.
    pub(crate) async fn durable(
        inputs: DurableInputs,
        tenant: &str,
        connection: &str,
        provider: ChatGpt,
        auth: DurableAuth,
        grant_suffix: &str,
    ) -> Result<Self, ()> {
        trogon_std::tls::install_default_crypto_provider();
        let endpoint = inputs.address.strip_prefix("http://127.0.0.1:").ok_or(())?;
        if endpoint
            .parse::<u16>()
            .ok()
            .is_none_or(|port| port == 0 || port.to_string() != endpoint)
            || connection.is_empty()
            || grant_suffix.is_empty()
            || grant_suffix.len() > 64
            || !grant_suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
                .iter()
                .any(|name| std::env::var_os(name).is_some())
        {
            return Err(());
        }
        let openbao = OpenBaoFixture::at(inputs.address, inputs.admin);
        let transport = BrokerTransport {
            broker: inputs.broker,
            executor: inputs.executor,
            restore: inputs.restore,
            servers: None,
        };
        let secret = SecretRef {
            id: durable_secret_ref(connection),
        };
        let grant_suffix = Some(grant_suffix.to_owned());
        let (registration, authorization) = match auth {
            DurableAuth::ChatGpt(registration, Some(grant)) => {
                if grant.registration != registration {
                    return Err(());
                }
                (registration, BrokerAuthorization::Enroll(Box::new(plan_token(grant))))
            }
            DurableAuth::ChatGpt(registration, None) => (registration, BrokerAuthorization::Restart),
            DurableAuth::UseChatGpt(registration, until) => (registration, BrokerAuthorization::UseChatGpt(until)),
            DurableAuth::OpenRouter(original) => {
                let setup = BrokerSetup {
                    transport,
                    openbao,
                    secret,
                    grant_suffix,
                    owner: custody_owner(tenant, None)?,
                    issuer: ROUTER_ISSUER.to_owned(),
                    resource: Some(ROUTER_RESOURCE.to_owned()),
                    authorization: match original {
                        Some(key) => BrokerAuthorization::Enroll(Box::new(router_token(key))),
                        None => BrokerAuthorization::Restart,
                    },
                    token_endpoint: None,
                    client_id: None,
                };
                let broker = Box::pin(BrokerFixture::open(tenant, connection, setup, NoRefresh)).await?;
                return Ok(Self {
                    broker,
                    isolated: None,
                    identity: None,
                });
            }
        };
        let identity = managed_identity::Setup {
            address: openbao.address.clone(),
            admin: openbao.admin.clone(),
            tenant: tenant.into(),
            subject: registration.subject_hash.clone(),
            create: !authorization.reopens(),
        };
        let setup = BrokerSetup {
            transport,
            openbao,
            secret,
            grant_suffix,
            owner: custody_owner(tenant, Some(&registration))?,
            issuer: CHATGPT_ISSUER.to_owned(),
            resource: Some(RESOURCE.to_owned()),
            authorization,
            token_endpoint: Some(TokenEndpoint::parse(TOKEN_ENDPOINT).map_err(|_| ())?),
            client_id: Some(registration.client_id.clone()),
        };
        let broker = Box::pin(BrokerFixture::open(
            tenant,
            connection,
            setup,
            ChatProvider {
                client: provider,
                registration,
            },
        ))
        .await?;
        let creating = identity.create;
        let mut fixture = Self {
            broker,
            isolated: None,
            identity: None,
        };
        match identity.open().await {
            Ok(identity) if identity.is_some() || !creating => {
                fixture.identity = identity;
                Ok(fixture)
            }
            _ => {
                if creating {
                    Box::pin(fixture.stop()).await;
                } else {
                    Box::pin(fixture.suspend()).await;
                }
                Err(())
            }
        }
    }

    pub(crate) fn executor(&self) -> Client {
        self.broker.executor.clone()
    }

    pub(crate) fn reply_key(&self) -> XKey {
        self.broker.executor_xkey.clone()
    }

    pub(crate) fn broker_public_key(&self) -> String {
        self.broker.service_xkey.public_key()
    }

    pub(crate) async fn restart(&mut self) {
        self.broker.restart().await;
    }

    pub(crate) async fn generation(&self) -> u64 {
        self.broker
            .history
            .load(&self.broker.secret_ref)
            .await
            .unwrap()
            .present()
            .unwrap()
            .bundle_generation
            .unwrap()
    }

    #[allow(dead_code)] // Only the Compose demo reopens stores.
    pub(crate) async fn suspend(mut self) {
        self.broker.stop().await;
    }

    pub(crate) async fn stop(self) {
        if self.close().await.is_err() {
            eprintln!("Unable to finish cleanup of disconnected demo credential");
        }
    }

    pub(crate) async fn close(mut self) -> Result<(), ()> {
        self.broker.stop().await;
        self.broker.withdraw().await;
        if let Some((mut bao, storage)) = self.isolated {
            bao.kill().await.expect("stop temporary OpenBao");
            storage.close().expect("remove temporary OpenBao storage");
            return Ok(());
        }
        let (store, locator) = self.broker.cleanup.as_ref().ok_or(())?;
        revoke(&self.broker.history, &self.broker.secret_ref, store, locator).await
    }
}

// Owner-authorized removal must work even for a connection that can no
// longer obtain a grant. Do not launch an executor or request decryption.
#[allow(dead_code)]
pub(crate) async fn remove_credential(
    inputs: DurableInputs,
    tenant: &str,
    connection: &str,
    registration: Option<&Registration>,
) -> Result<(), ()> {
    if inputs.address != "http://127.0.0.1:8200" {
        return Err(());
    }
    let js = async_nats::jetstream::new(inputs.broker);
    let bao = OpenBaoFixture::at(inputs.address, inputs.admin);
    remove_from_store(js, &bao, tenant, connection, registration).await
}

async fn remove_from_store(
    js: async_nats::jetstream::Context,
    bao: &OpenBaoFixture,
    tenant: &str,
    connection: &str,
    registration: Option<&Registration>,
) -> Result<(), ()> {
    use trogon_secrets_service::broker_material::LiveTokenSetOwnerKey;
    use trogonai_proto::secrets::credentials::v1alpha1::credential_subject::Subject;
    let secret = SecretRef {
        id: durable_secret_ref(connection),
    };
    let config = CredentialHistoryStoreConfig::new(parent());
    js.get_stream(&config.stream).await.map_err(|_| ())?;
    let history = CredentialHistoryStore::open(js.clone(), config).await.map_err(|_| ())?;
    let snapshot = history.load(&secret).await.map_err(|_| ())?;
    let credential = snapshot.present().ok_or(())?;
    let Some(Subject::ConnectionRef(subject)) = credential.subject.subject.as_ref() else {
        return Err(());
    };
    if subject.connection_id.value != connection
        || subject.resource_parent.as_option() != Some(&project())
        || credential.current_version.secret.as_option() != Some(&secret)
    {
        return Err(());
    }
    let key = LiveTokenSetOwnerKey::new(tenant_node(), parent(), secret.clone()).map_err(|_| ())?;
    let owners = LiveTokenSetOwnerRegistry::open(&js, "BROKER_TEST_TOKEN_SET_OWNERS")
        .await
        .map_err(|_| ())?;
    let locator = owners.load(&key).await.map_err(|_| ())?.locator();
    if &locator != token_set_ref(custody_owner(tenant, registration)?, &secret, 1).locator() {
        return Err(());
    }
    let metadata = bao.store.token_set_metadata_path(&locator);
    let destroy = bao
        .store
        .token_set_data_path(&locator)
        .replacen("/data/", "/destroy/", 1);
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| ())?;
    let token = openbao_fixture::scoped_token_with_admin(
        &http,
        &bao.address,
        &bao.admin,
        Duration::from_secs(30),
        &format!("demo-{}-disconnect", secret.id),
        &format!(
            r#"path "{metadata}" {{ capabilities = ["read"] }}
                    path "{destroy}" {{ capabilities = ["update"] }}"#
        ),
    )
    .await?;
    let store =
        OpenBaoSecretStore::new(&bao.address, token.as_str(), OpenBaoTransport::PlaintextAllowed).map_err(|_| ())?;
    revoke(&history, &secret, &store, &locator).await
}

async fn revoke(
    history: &History,
    secret: &SecretRef,
    store: &OpenBaoSecretStore,
    locator: &TokenSetLocator,
) -> Result<(), ()> {
    use trogon_secret_store::{SecretDestroyReason, SecretStoreTokenSetDestroy};
    use trogon_secrets_service::broker_credential_history::RevokeCredentialCommand;
    use trogonai_proto::secrets::credentials::v1alpha1::{CredentialLifecycle, RevokeCredential};

    let revoke = RevokeCredentialCommand {
        stream_id: credential_history_stream_id(&parent(), secret).map_err(|_| ())?,
        command: RevokeCredential {
            secret_ref: MessageField::some(secret.clone()),
            resource_parent: MessageField::some(parent()),
        },
    };
    // A crash between the event and OpenBao cleanup leaves an already
    // revoked record. Only retry destruction for that same credential.
    let before = history.load(secret).await.map_err(|_| ())?;
    if before.present().ok_or(())?.lifecycle.as_known() != Some(CredentialLifecycle::Revoked) {
        CommandExecution::new(history.inner(), &revoke)
            .execute()
            .await
            .map_err(|_| ())?;
    }
    let snapshot = history.load(secret).await.map_err(|_| ())?;
    let revoked = snapshot.present().ok_or(())?;
    if revoked.lifecycle.as_known() != Some(CredentialLifecycle::Revoked) {
        return Err(());
    }
    let version = CredentialVersion::new(revoked.current_version.version).map_err(|_| ())?;
    let reason = SecretDestroyReason::new("local provider disconnect").map_err(|_| ())?;
    store
        .destroy_token_set(&TokenSetRef::new(locator.clone(), version), &reason)
        .await
        .map_err(|_| ())
}

#[derive(Clone)]
struct NoRefresh;

#[async_trait]
impl ProviderHttp for NoRefresh {
    async fn post(&self, _: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        Err(ProviderHttpError::NoResponse)
    }
}

#[derive(Clone)]
struct ChatProvider {
    client: ChatGpt,
    registration: Registration,
}

#[derive(serde::Serialize)]
struct RefreshReply<'a> {
    access_token: &'a str,
    refresh_token: &'a str,
    token_type: &'static str,
    expires_in: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    earliest_refresh_at: Option<u64>,
    scope: String,
}

#[async_trait]
impl ProviderHttp for ChatProvider {
    async fn post(&self, request: ProviderHttpRequest) -> Result<ProviderHttpResponse, ProviderHttpError> {
        use trogon_secrets_service::chatgpt::Error as ChatError;

        let ProviderRequestBody::Form(fields) = request.body else {
            return Err(ProviderHttpError::NoResponse);
        };
        let fields = Zeroizing::new(fields);
        let field = |name| {
            fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        if request.endpoint.as_url().as_str() != TOKEN_ENDPOINT
            || !matches!(request.authorization, ProviderAuthorization::None)
            || !request.extra_headers.is_empty()
            || fields.len() != 4
            || field("grant_type") != Some("refresh_token")
            || field("client_id") != Some(self.registration.client_id.as_str())
            || field("resource") != Some(RESOURCE)
        {
            return Err(ProviderHttpError::NoResponse);
        }
        let refresh = SecretString::new(field("refresh_token").ok_or(ProviderHttpError::NoResponse)?)
            .map_err(|_| ProviderHttpError::NoResponse)?;
        let grant = match tokio::time::timeout(request.timeout, self.client.refresh(&self.registration, refresh)).await
        {
            Ok(Ok(grant)) => grant,
            Ok(Err(ChatError::InvalidGrant)) => {
                return Ok(ProviderHttpResponse {
                    status: 400,
                    retry_after: None,
                    body: br#"{"error":"invalid_grant"}"#.to_vec(),
                });
            }
            Ok(Err(ChatError::RateLimited { retry_after })) => {
                return Ok(ProviderHttpResponse {
                    status: 429,
                    retry_after,
                    body: Vec::new(),
                });
            }
            Ok(Err(ChatError::Unreachable)) => return Err(ProviderHttpError::Unreachable),
            _ => return Err(ProviderHttpError::NoResponse),
        };
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| ProviderHttpError::NoResponse)?
            .as_secs() as i64;
        if grant.registration != self.registration || grant.expires_at <= now {
            return Err(ProviderHttpError::NoResponse);
        }
        let body = serde_json::to_vec(&RefreshReply {
            access_token: grant.access.as_str(),
            refresh_token: grant.refresh.as_str(),
            token_type: "Bearer",
            expires_in: grant.expires_at - now,
            earliest_refresh_at: grant.earliest_refresh_at,
            scope: grant.scopes.join(" "),
        })
        .map_err(|_| ProviderHttpError::NoResponse)?;
        Ok(ProviderHttpResponse {
            status: 200,
            retry_after: None,
            body,
        })
    }
}

#[derive(serde::Deserialize)]
struct Initialization {
    keys: [SecretString; 1],
    root_token: SecretString,
}

async fn local_openbao() -> (Child, TempDir, OpenBaoFixture) {
    // OpenBaoSecretStore uses the environment's HTTP proxy settings.
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        assert!(std::env::var_os(name).is_none(), "unset HTTP proxies for local custody");
    }
    let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let bind = socket.local_addr().unwrap();
    let cluster_socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let cluster = cluster_socket.local_addr().unwrap();
    let address = format!("http://{bind}");
    // Each broker owns its vault. Keep the unseal material in memory only.
    let mut builder = tempfile::Builder::new();
    builder.prefix("console-openbao-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let storage = builder.tempdir().expect("create private OpenBao directory");
    std::fs::create_dir(storage.path().join("data")).expect("create OpenBao Raft directory");
    let mut config = tempfile::Builder::new()
        .suffix(".hcl")
        .tempfile_in(storage.path())
        .unwrap();
    writeln!(
        config,
        r#"
api_addr = "{address}"
cluster_addr = "https://{cluster}"
storage "raft" {{
    path = "./data"
    node_id = "console"
    performance_multiplier = 1
}}
listener "tcp" {{
    address = "{bind}"
    cluster_address = "{cluster}"
    tls_disable = true
}}
"#
    )
    .unwrap();
    drop((socket, cluster_socket));
    let bao = std::env::split_paths(&std::env::var_os("PATH").expect("executable search path"))
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("bao"))
        .find(|path| path.is_file())
        .expect("install the OpenBao CLI for local custody");
    let mut child = Command::new(bao)
        .current_dir(storage.path())
        .arg("server")
        .arg("-config")
        .arg(config.path())
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("launch temporary loopback OpenBao");
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    let init = format!("{address}/v1/sys/init");
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            assert!(child.try_wait().unwrap().is_none(), "temporary OpenBao exited");
            if let Ok(response) = http.get(&init).send().await {
                let state: serde_json::Value = response.error_for_status().unwrap().json().await.unwrap();
                assert!(state["initialized"] == false, "expected a new OpenBao instance");
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("temporary OpenBao startup");
    let initialized: Initialization = http
        .put(init)
        .json(&serde_json::json!({"secret_shares": 1, "secret_threshold": 1}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .expect("initialize OpenBao");
    http.put(format!("{address}/v1/sys/unseal"))
        .json(&std::collections::BTreeMap::from([(
            "key",
            initialized.keys[0].as_str(),
        )]))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .expect("unseal OpenBao");
    // A newly unsealed Raft server may still be electing its first leader.
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            assert!(child.try_wait().unwrap().is_none(), "temporary OpenBao exited");
            if let Ok(health) = http.get(format!("{address}/v1/sys/health")).send().await
                && health.status() == reqwest::StatusCode::OK
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("elect local OpenBao leader");
    http.post(format!("{address}/v1/sys/mounts/secret"))
        .header("X-Vault-Token", initialized.root_token.as_str())
        .json(&serde_json::json!({"type": "kv", "options": {"version": "2"}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .expect("enable OpenBao KV v2");
    let fixture = OpenBaoFixture::at(address, Zeroizing::new(initialized.root_token.as_str().to_owned()));
    (child, storage, fixture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broker_admits_only_the_grants_bound_to_its_provider() {
        let prompt = acquire_request("prompt");
        let models = request_for_grant("catalog", MODELS);
        let key = request_for_grant("verify", OPENROUTER_KEY);
        let chat = GrantPins::new(FixtureTarget::ChatGpt, None);
        let router = GrantPins::new(FixtureTarget::OpenRouter, None);
        assert_eq!(chat.admit(&prompt).unwrap(), GRANT);
        assert_eq!(chat.admit(&models).unwrap(), MODELS);
        assert!(chat.admit(&key).is_err());
        assert_eq!(FixtureTarget::ChatGpt.host(), "api.openai.com");
        assert_eq!(router.admit(&key).unwrap(), OPENROUTER_KEY);
        assert!(router.admit(&prompt).is_err());
        assert!(router.admit(&models).is_err());
        assert_eq!(FixtureTarget::OpenRouter.host(), "openrouter.ai");
    }

    #[test]
    fn replacement_needs_one_exact_local_authorization() {
        use trogonai_proto::secrets::broker::v1alpha1::ReplaceRejectedAccess;
        let pins = GrantPins::new(FixtureTarget::ChatGpt, None);
        let mut request = request_for_grant("read-again", MODELS);
        let mut replacement = ReplaceRejectedAccess {
            rejected_credential_generation: 3,
            ..Default::default()
        };
        let original = replacement.original_acquisition_ref.get_or_insert_default();
        original.tenant_id = tenant_node().into();
        original.resource_parent = project().into();
        original.acquisition_id.get_or_insert_default().sha256 = vec![1; 32];
        let id = request.invocation_id.as_option().unwrap().clone();
        let initial = request.clone();
        request.purpose.get_or_insert_default().purpose =
            Some(acquisition_purpose::Purpose::Replacement(Box::new(replacement.clone())));
        assert!(pins.admit(&request).is_err(), "unverified replacement must be refused");
        assert!(pins.reserve_read(GRANT, id.clone(), replacement.clone()).is_err());
        pins.reserve_read(MODELS, id, replacement).unwrap();
        assert!(pins.admit(&initial).is_err());
        let mut wrong_grant = request_for_grant("read-again", GRANT);
        wrong_grant.purpose = request.purpose.clone();
        assert!(pins.admit(&wrong_grant).is_err());
        let mut wrong_invocation = request.clone();
        wrong_invocation.invocation_id.get_or_insert_default().value.push('x');
        assert!(pins.admit(&wrong_invocation).is_err());
        for change_generation in [true, false] {
            let mut wrong = request.clone();
            let Some(acquisition_purpose::Purpose::Replacement(value)) =
                &mut wrong.purpose.get_or_insert_default().purpose
            else {
                unreachable!()
            };
            if change_generation {
                value.rejected_credential_generation += 1;
            } else {
                value
                    .original_acquisition_ref
                    .get_or_insert_default()
                    .acquisition_id
                    .get_or_insert_default()
                    .sha256 = vec![2; 32];
            }
            assert!(pins.admit(&wrong).is_err());
        }
        let mut prepared = initial;
        pins.prepare_read(&mut prepared);
        assert_eq!(prepared, request);
        assert_eq!(pins.admit(&request).unwrap(), MODELS);
        assert!(pins.admit(&request).is_err(), "replacement was already consumed");
    }

    #[test]
    fn durable_grants_require_the_current_route_and_executor_lifetime() {
        let boot = uuid::Uuid::new_v4().to_string();
        let pins = GrantPins::new(FixtureTarget::ChatGpt, Some(boot.clone()));
        let id = format!("models-{boot}");
        let current = request_for_grant("catalog", &id);
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert!(pins.admit(&current).is_err());
        assert!(pins.activate(MODELS, &id, now - 1).is_err());
        assert!(pins.activate(MODELS, MODELS, now + 60).is_err());
        assert!(pins.activate(GRANT, &id, now + 60).is_err());
        assert!(pins.activate(OPENROUTER_KEY, &format!("key-{boot}"), now + 60).is_err());
        pins.activate(MODELS, &id, now + 60).unwrap();
        assert_eq!(pins.admit(&current).unwrap(), id);
        for denied in [
            request_for_grant("catalog", "models-prior"),
            request_for_grant("catalog", MODELS),
            request_for_grant("catalog", &format!("key-{boot}")),
            request_for_grant("catalog", &format!("grant-{boot}")),
        ] {
            assert!(pins.admit(&denied).is_err());
        }
        let next = format!("models-{}", uuid::Uuid::new_v4());
        pins.activate(MODELS, &next, now + 60).unwrap();
        assert!(pins.admit(&current).is_err());
        assert_eq!(pins.admit(&request_for_grant("catalog", &next)).unwrap(), next);
        pins.clear().unwrap();
        assert!(pins.admit(&request_for_grant("catalog", &next)).is_err());
    }

    #[test]
    fn plan_enrollment_uses_the_same_scope_order_as_custody_refresh() {
        let grant = Grant {
            registration: Registration {
                client_id: "registered".into(),
                subject_hash: "a".repeat(43),
            },
            access: SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap(),
            refresh: SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap(),
            expires_at: 100,
            earliest_refresh_at: None,
            scopes: vec!["profile".into(), "email".into(), "profile".into()],
        };
        assert_eq!(
            plan_token(grant).granted_scope,
            Some(vec!["email".to_owned(), "profile".to_owned()])
        );
    }

    #[test]
    fn durable_custody_pins_registration_and_isolates_provider_and_connection() {
        let registration = Registration {
            client_id: "registered".into(),
            subject_hash: "a".repeat(43),
        };
        let original = custody_owner("tenant", Some(&registration)).unwrap();
        assert_eq!(original, custody_owner("tenant", Some(&registration)).unwrap());
        assert_ne!(original, custody_owner("other", Some(&registration)).unwrap());
        assert_ne!(original, custody_owner("tenant", None).unwrap());
        let changed = Registration {
            subject_hash: "b".repeat(43),
            ..registration.clone()
        };
        assert_ne!(original, custody_owner("tenant", Some(&changed)).unwrap());
        let changed = Registration {
            client_id: "another".into(),
            ..registration
        };
        assert_ne!(original, custody_owner("tenant", Some(&changed)).unwrap());
        let secret = durable_secret_ref("first");
        assert_eq!(secret.len(), 43);
        assert_eq!(secret, durable_secret_ref("first"));
        assert_ne!(secret, durable_secret_ref("second"));
    }

    #[tokio::test]
    #[ignore = "requires local OpenBao and Docker for isolated JetStream"]
    async fn owner_removal_never_needs_an_executor_or_a_decryption_grant() {
        use trogon_nats::test_support::JetStreamTestServer;
        trogon_std::tls::install_default_crypto_provider();
        let server = JetStreamTestServer::start().await;
        let js = server.jetstream().await;
        let (mut process, _storage, bao) = local_openbao().await;
        let history = CredentialHistoryStore::open(js.clone(), CredentialHistoryStoreConfig::new(parent()))
            .await
            .unwrap();
        let tenant = KeyPair::new_account().public_key();
        let connection = "enrolled";
        let secret = SecretRef {
            id: durable_secret_ref(connection),
        };
        let initial = token_set_ref(custody_owner(&tenant, None).unwrap(), &secret, 1);
        let restore = JetStreamTestServer::start().await;
        let inputs = DurableInputs {
            broker: server.client().await,
            executor: server.client().await,
            restore: restore.client().await,
            address: bao.address.clone(),
            admin: bao.admin.clone(),
        };
        let key = SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap();
        let fixture = Box::pin(NativeBrokerFixture::durable(
            inputs,
            &tenant,
            connection,
            ChatGpt::production().unwrap(),
            DurableAuth::OpenRouter(Some(key)),
            &uuid::Uuid::new_v4().to_string(),
        ))
        .await
        .unwrap();
        fixture.suspend().await;
        let executors = || js.get_stream("BROKER_TEST_EXECUTORS");
        let issued = executors().await.unwrap().cached_info().state.last_sequence;
        assert!(
            remove_from_store(js.clone(), &bao, "another", connection, None)
                .await
                .is_err()
        );
        assert!(
            remove_from_store(js.clone(), &bao, &tenant, "another", None)
                .await
                .is_err()
        );
        assert!(history.admit_refresh(&secret).await.is_ok());
        remove_from_store(js.clone(), &bao, &tenant, connection, None)
            .await
            .unwrap();
        assert!(history.admit_refresh(&secret).await.is_err());
        remove_from_store(js.clone(), &bao, &tenant, connection, None)
            .await
            .unwrap();
        assert_eq!(executors().await.unwrap().cached_info().state.last_sequence, issued);
        let path = bao.store.token_set_metadata_path(initial.locator());
        let metadata: serde_json::Value = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("{}/v1/{path}", bao.address))
            .header("X-Vault-Token", bao.admin.as_str())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(metadata["data"]["versions"]["1"]["destroyed"], true);
        process.kill().await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires local OpenBao and Docker for isolated JetStream"]
    async fn openrouter_key_reopens_from_custody_and_disconnect_removes_storage() {
        use async_nats::{HeaderMap, RequestErrorKind};
        use buffa::Message as _;
        use grpc_nats_micro::{ContentType, constants::HEADER_CONTENT_TYPE, status_codec::decode_reply};
        use trogonai_proto::secrets::broker::v1alpha1::{
            AcquireCredentialResponse, CredentialReply, acquire_credential_response, credential_reply,
        };
        let tenant = KeyPair::new_account().public_key();
        let connection = "C".repeat(43);
        let key = SecretString::new(uuid::Uuid::new_v4().to_string()).unwrap();
        let mut fixture = Box::pin(NativeBrokerFixture::start_openrouter(&tenant, &connection, key.clone())).await;
        let storage = fixture.isolated.as_ref().unwrap().1.path().to_owned();
        assert!(storage.join("data").read_dir().unwrap().next().is_some());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(storage.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        }
        let subject = format!("{tenant}.secrets-broker.v1.service.{SERVICE}.CredentialBrokerService.AcquireCredential");
        let executor = fixture.executor();
        for invocation in ["initial", "reopened"] {
            if invocation == "reopened" {
                fixture.restart().await;
            }
            let mut headers = HeaderMap::new();
            headers.insert(HEADER_CONTENT_TYPE, ContentType::Protobuf.header_value());
            let request = request_for_grant(invocation, OPENROUTER_KEY);
            let payload = bytes::Bytes::from(request.encode_to_vec());
            let response = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match executor
                        .request_with_headers(subject.clone(), headers.clone(), payload.clone())
                        .await
                    {
                        Err(e) if e.kind() == RequestErrorKind::NoResponders => {
                            tokio::time::sleep(Duration::from_millis(10)).await
                        }
                        reply => break reply.expect("broker acquisition"),
                    }
                }
            })
            .await
            .unwrap();
            let reply: AcquireCredentialResponse =
                decode_reply(response.headers.as_ref(), &response.payload, ContentType::Protobuf)
                    .expect("broker reply");
            let sealed = reply
                .result
                .and_then(|result| match result {
                    acquire_credential_response::Result::Credential(reply) => Some(reply),
                    _ => None,
                })
                .expect("sealed key");
            let plaintext = Zeroizing::new(
                fixture
                    .reply_key()
                    .open(&sealed.xkey_sealed_reply, &fixture.broker.service_xkey)
                    .unwrap(),
            );
            let reply = CredentialReply::decode_from_slice(&plaintext).unwrap();
            assert!(
                matches!(reply.credential, Some(credential_reply::Credential::AccessCredential(material)) if material == key.as_str().as_bytes())
            );
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64;
            let until = reply.access_metadata.valid_until.seconds;
            assert!(until > now && until <= now + 3600);
            assert_eq!(fixture.generation().await, 1);
        }
        fixture.stop().await;
        assert!(!storage.exists());
    }
}
