//! Local gateway broker. Only the scoped executor and the broker's
//! public reply key leave the fixture. The grant enters custody by value.
#![allow(clippy::expect_used, clippy::unwrap_used)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        constant_outside_constants_module,
        serde_json_macro,
        reason = "this is test support that the gateway's local-console example also compiles, so the lints' test exemption misses it"
    )
)]

use std::io::Write as _;
use std::process::Stdio;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use tempfile::TempDir;

use tokio::process::{Child, Command};
use trogon_secrets_service::chatgpt::{ChatGpt, Grant, Registration};
use trogon_secrets_service::provider_grants::{ProviderAuthorization, ProviderRequestBody};
use zeroize::Zeroizing;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use trogon_secret_store::{SecretDestroyReason, SecretStoreTokenSetDestroy};
use trogon_secrets_service::broker_credential_history::RevokeCredentialCommand;
use trogon_secrets_service::broker_material::LiveTokenSetOwnerKey;
use trogon_secrets_service::chatgpt::Error as ChatError;
use trogon_std::env::{ReadEnv as _, SystemEnv};
use trogonai_secrets_credentials_proto::v1alpha1::credential_subject::Subject;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialLifecycle, RevokeCredential};

#[path = "managed_broker/constants.rs"]
mod managed_broker_constants;
#[path = "managed_identity.rs"]
mod managed_identity;
#[allow(dead_code)]
#[path = "openbao.rs"]
mod openbao_fixture;
use managed_broker_constants::{
    AUTHORIZATION_GENERATION, CHATGPT_ISSUER, RESOURCE, ROUTER_ISSUER, ROUTER_RESOURCE, TOKEN_ENDPOINT,
};
include!("broker_runtime.rs");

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
        rejected: trogonai_credential_broker_proto::v1alpha1::ReplaceRejectedAccess,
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
        connection: &trogonai_connections_proto::connections::state::v1alpha1::Connection,
    ) -> Result<trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAccount, ()> {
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

    pub(crate) async fn start(
        servers: &mut Vec<TlsTestServer>,
        tenant: &str,
        connection: &str,
        grant: Grant,
        provider: ChatGpt,
    ) -> Self {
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
            servers,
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

    pub(crate) async fn start_openrouter(
        servers: &mut Vec<TlsTestServer>,
        tenant: &str,
        connection: &str,
        key: SecretString,
    ) -> Self {
        trogon_std::tls::install_default_crypto_provider();
        let (bao, storage, openbao) = local_openbao().await;
        let broker = Box::pin(BrokerFixture::start(
            servers,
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
        if !loopback(&inputs.address)
            || connection.is_empty()
            || grant_suffix.is_empty()
            || grant_suffix.len() > 64
            || !grant_suffix.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
                .iter()
                .any(|name| SystemEnv.var_os(name).is_some())
        {
            return Err(());
        }
        let openbao = OpenBaoFixture::at(inputs.address, inputs.admin);
        let transport = BrokerTransport {
            broker: inputs.broker,
            executor: inputs.executor,
            restore: inputs.restore,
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

    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            debug_remnants,
            reason = "the demo's operator reads the failed cleanup from its stderr"
        )
    )]
    pub(crate) async fn stop(mut self) {
        if self.close().await.is_err() {
            tracing::warn!("Unable to finish cleanup of disconnected demo credential");
        }
    }

    pub(crate) async fn close(&mut self) -> Result<(), ()> {
        self.broker.stop().await;
        self.broker.withdraw().await;
        if let Some((mut bao, storage)) = self.isolated.take() {
            bao.kill().await.expect("stop temporary OpenBao");
            storage.close().expect("remove temporary OpenBao storage");
            return Ok(());
        }
        let (store, locator) = self.broker.cleanup.as_ref().ok_or(())?;
        revoke(&self.broker.history, &self.broker.secret_ref, store, locator).await
    }
}

#[allow(dead_code)] // Only the Compose demo reopens stores.
fn loopback(address: &str) -> bool {
    address.strip_prefix("http://127.0.0.1:").is_some_and(|port| {
        port.parse::<u16>()
            .is_ok_and(|number| number != 0 && number.to_string() == port)
    })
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
    if !loopback(&inputs.address) {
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

#[derive(serde::Serialize)]
struct InitializeRequest {
    secret_shares: u8,
    secret_threshold: u8,
}

#[derive(serde::Serialize)]
struct MountKvRequest {
    r#type: &'static str,
    options: KvOptions,
}

#[derive(serde::Serialize)]
struct KvOptions {
    version: &'static str,
}

#[derive(serde::Deserialize)]
struct Initialization {
    keys: [SecretString; 1],
    root_token: SecretString,
}

/// The server starts in `directory` without the caller's environment. A version manager shim needs that
/// environment to choose a version, so it exits at once: skip it and use the first program that can run.
async fn openbao_program(search_path: &std::ffi::OsStr, directory: &std::path::Path) -> Option<std::path::PathBuf> {
    for dir in std::env::split_paths(search_path).filter(|dir| dir.is_absolute()) {
        let program = dir.join("bao");
        let version = Command::new(&program)
            .arg("version")
            .current_dir(directory)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status();
        if tokio::time::timeout(Duration::from_secs(10), version)
            .await
            .is_ok_and(|status| status.is_ok_and(|status| status.success()))
        {
            return Some(program);
        }
    }
    None
}

pub(crate) async fn local_openbao() -> (Child, TempDir, OpenBaoFixture) {
    // OpenBaoSecretStore uses the environment's HTTP proxy settings.
    for name in ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        assert!(SystemEnv.var_os(name).is_none(), "unset HTTP proxies for local custody");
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
    builder.permissions(std::fs::Permissions::from_mode(0o700));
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
    let search_path = SystemEnv.var_os("PATH").expect("executable search path");
    let bao = openbao_program(&search_path, storage.path())
        .await
        .expect("install the OpenBao CLI for local custody; a version manager shim alone is not enough");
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
        .json(&InitializeRequest {
            secret_shares: 1,
            secret_threshold: 1,
        })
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
        .json(&MountKvRequest {
            r#type: "kv",
            options: KvOptions { version: "2" },
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .expect("enable OpenBao KV v2");
    let fixture = OpenBaoFixture::at(address, Zeroizing::new(initialized.root_token.as_str().to_owned()));
    (child, storage, fixture)
}

#[cfg(test)]
#[path = "managed_broker_tests.rs"]
mod tests;
