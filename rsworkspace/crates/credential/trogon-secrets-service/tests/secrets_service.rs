//! The secrets service started against a real NATS server and a stand-in for
//! OpenBao's AppRole login: what it refuses to start on, that it serves
//! releases until it is told to stop, and that it announces a revocation to the
//! credential's holder while it does.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use trogon_secrets_service::StaticTenantOwners;
use trogon_secrets_service::capsule::{
    CapsuleCipher, CapsuleServerError, RegisteredCapsuleAdmission, StaticCapsuleRegistry,
};

use async_nats::header::NATS_MESSAGE_ID;
use async_nats::jetstream::stream;
use async_nats::{HeaderMap, RequestErrorKind};
use axum::Router;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::IntoResponse;
use axum::routing::post;
use buffa::Message as _;
use bytes::Bytes;
use nkeys::{KeyPair, XKey};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
#[cfg(feature = "connector-authority")]
use trogon_connector_control::admin::{AdminAction, AdminContext, AdminParent};
#[cfg(feature = "connector-authority")]
use trogon_connector_control::operator_admission::{ActionAuthority, AuthorityError, AuthorityFacts};
use trogon_credential_aggregate::proto::revoked_to_proto;
use trogon_credential_aggregate::{CREDENTIAL_EVENT_SUBJECT_PREFIX, CREDENTIAL_STREAM, credential_event_subject};
use trogon_credential_domain::{
    CredentialIdentity, CredentialKind, CredentialOwnerId, CredentialRef, CredentialScope, CredentialVersion,
    RuntimeServiceId, SourceKind,
};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_decider_runtime::{EventEncode, EventType as _};
use trogon_nats::ConnectError;
use trogon_nats::jetstream::is_get_stream_not_found;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secrets_service::account_identity::{
    ACCOUNT_IDENTITY_REGISTRY_BUCKET, AccountIdentityAuthorityOwner, UnavailableAccountIdentityAuthority,
    UnavailableAccountIdentityKeys, XkeyAccountIdentityProbeSealer,
};
use trogon_secrets_service::authorization_code_custody::{
    AuthorizationCodeAdmissionVerifier, AuthorizationCodeEffect, AuthorizationCodeEffectRequest,
    AuthorizationCodeStage, EXCHANGE_JOURNAL_BUCKET, EXCHANGE_JOURNAL_MIN_MAX_AGE, NativeCodeExchange,
    NativeCodeExchangeError, StageAuthorizationCodeRequest, StageFailure, StagedAuthorizationCode,
    XkeySealedCodeOpener, XkeySealedVerifierOpener,
};
use trogon_secrets_service::broker::admission::{NativeAdmission, UnavailableFacts};
#[cfg(feature = "connector-authority")]
use trogon_secrets_service::broker::startup::{BrokerStartupError, NativeConnectorExchangeRoute};
use trogon_secrets_service::broker::store::RESTORE_FENCE_BUCKET;
use trogon_secrets_service::broker::{BrokerStoreConfig, NativeBroker, NativeBrokerPorts, RestoreFence};
use trogon_secrets_service::broker_credential_history::CredentialHistoryStoreConfig;
#[cfg(feature = "connector-authority")]
use trogon_secrets_service::broker_material::ValidityPolicy;
use trogon_secrets_service::capsule::{
    CAPSULE_BUCKET, CAPSULE_BUCKET_MIN_MAX_AGE, CapsuleCaller, UnavailableCapsuleRegistry,
};
use trogon_secrets_service::custody_startup::{NativeCustody, NativeCustodyError, NativeCustodyPorts};
use trogon_secrets_service::provider_grants::{ProviderGrantError, ProviderTokens};
#[cfg(feature = "connector-authority")]
use trogon_secrets_service::stage_custody::material_adapter::{
    StageDestroyContext, StageMaterialAdapterError, StagePromotionContext, StagePromotionContextSource,
};
use trogon_secrets_service::stage_custody::{
    AttemptStageFacts, CommittedActivation, PromotedStageMaterial, StageAuthority, StageCaller, StageError,
    StageMaterial, StageMaterialPromotion,
};
use trogon_secrets_service::{
    AdmissionLimit, ConfigSetting, INVALIDATION_PUBLISHER_DURABLE, INVALIDATION_STREAM, InvalidationStream,
    InvalidationStreamMismatchError, ReleaseSources, RequesterXkey, SecretsService, SecretsServiceError, ServiceArgs,
    ServiceConfig, TenantAccount,
};
use trogon_std::SecretString;
use trogon_std::env::InMemoryEnv;
use trogon_std::fs::MemFs;
use trogon_std::log_capture::{CapturedEvents, LevelFilter};
use trogon_std::time::SystemClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptRef, CredentialResourceParent, ProjectResourceParent, StagePromotionProtection,
    credential_resource_parent,
};
use trogonai_gateway_proto::credentials::v1;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_exchange_proto::v1alpha1::{CredentialAddress, ReleaseInvalidated, ReleaseInvalidationReason};
use uuid::Uuid;

const TENANT_OWNERS_FILE: &str = "/etc/trogon/tenant-owners.toml";
const RELEASE_POLICIES_FILE: &str = "/etc/trogon/release-policies.toml";
const SECRET_ID_FILE: &str = "/run/secrets/fake-secret-id";
const SECRET_ID: &str = "fake-secret-id";
const ROTATED_SECRET_ID: &str = "fake-rotated-secret-id";
/// What OpenBao answers a login whose secret id it does not know.
const INVALID_SECRET_ID: &str = "fake-invalid-secret-id";
const SECRET_ID_RETRYING: &str = "could not read the OpenBao AppRole secret id; retrying";
/// The credential owner every test tenant holds.
const OWNER: &str = "project-1";
const SEED_VARIABLE: &str = "FAKE_SERVICE_XKEY_SEED";
const APPROLE_LOGIN: &str = "/v1/auth/approle/login";
const LOGIN_ANSWER: &str = r#"{"auth":{"client_token":"fake-login-token","lease_duration":3600,"renewable":true}}"#;
/// What a sealed OpenBao answers a login with.
const SEALED: &str = "fake-sealed";
/// A NATS server address nothing listens on.
const UNREACHABLE_NATS: &str = "127.0.0.1:1";
/// A NATS credentials file no deployment provisioned.
const MISSING_CREDS_FILE: &str = "/nonexistent/trogon-secrets-service/fake.creds";
const RELEASE_POLICIES: &str = r#"
[[policies]]
owner_id = "project-1"
credential_id = "0190a5b4-7c1e-7d2a-9f3b-6c8d4e2a1b0f"
runtime_services = ["billing-runner"]
hosts = ["api.github.com"]
headers = ["authorization"]
"#;
const SERVING_WITHIN: Duration = Duration::from_secs(10);
/// Long enough for the credential stream lookup over a connection that never
/// reaches a server to give up.
const REFUSED_WITHIN: Duration = Duration::from_secs(30);
const STOPPED_WITHIN: Duration = Duration::from_secs(10);
const SERVING: &str = "the secrets service is serving releases";

async fn serve_openbao(app: Router) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let serving = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (address, serving)
}

/// Answers OpenBao's AppRole login with a token and nothing else.
async fn fake_openbao() -> (String, JoinHandle<()>) {
    serve_openbao(Router::new().route(
        APPROLE_LOGIN,
        post(|| async { ([(CONTENT_TYPE, "application/json")], LOGIN_ANSWER) }),
    ))
    .await
}

/// Accepts an AppRole login only with `secret_id`, refusing any other the way
/// OpenBao refuses a destroyed one.
async fn openbao_accepting(secret_id: &'static str) -> (String, JoinHandle<()>) {
    serve_openbao(Router::new().route(
        APPROLE_LOGIN,
        post(move |login: axum::Json<serde_json::Value>| async move {
            if login["secret_id"] == secret_id {
                ([(CONTENT_TYPE, "application/json")], LOGIN_ANSWER).into_response()
            } else {
                (StatusCode::BAD_REQUEST, INVALID_SECRET_ID).into_response()
            }
        }),
    ))
    .await
}

/// Refuses every AppRole login the way a sealed OpenBao does, and signals
/// each attempt on the returned [`Notify`].
async fn sealed_openbao() -> (String, Arc<Notify>, JoinHandle<()>) {
    let attempted = Arc::new(Notify::new());
    let signal = Arc::clone(&attempted);
    let (address, serving) = serve_openbao(Router::new().route(
        APPROLE_LOGIN,
        post(move || {
            signal.notify_one();
            async { (StatusCode::SERVICE_UNAVAILABLE, SEALED) }
        }),
    ))
    .await;
    (address, attempted, serving)
}

async fn create_credential_stream(server: &JetStreamTestServer) {
    server
        .jetstream()
        .await
        .create_stream(stream::Config {
            name: CREDENTIAL_STREAM.to_owned(),
            subjects: vec![format!("{CREDENTIAL_EVENT_SUBJECT_PREFIX}.>")],
            ..Default::default()
        })
        .await
        .unwrap();
}

/// Provisions the invalidation stream the way an operator would, since the
/// service only checks it.
async fn create_invalidation_stream(server: &JetStreamTestServer, config: stream::Config) {
    server.jetstream().await.create_stream(config).await.unwrap();
}

/// The streams a service needs before it takes a release.
async fn create_streams(server: &JetStreamTestServer) {
    create_credential_stream(server).await;
    create_invalidation_stream(server, InvalidationStream::config(NonZeroUsize::MIN)).await;
}

/// The environment the service is deployed with: NATS at `nats` without TLS,
/// OpenBao at `openbao` without TLS, the sealing key seed in a variable, and
/// the single replica a one-node test server can give the invalidation stream.
fn environment(nats: &str, openbao: &str) -> InMemoryEnv {
    let env = InMemoryEnv::new();
    for (setting, value) in [
        (ConfigSetting::NatsUrl, nats),
        (ConfigSetting::NatsTlsDisabled, "true"),
        (ConfigSetting::OpenBaoAddress, openbao),
        (ConfigSetting::OpenBaoTlsDisabled, "true"),
        (ConfigSetting::OpenBaoMount, "secret"),
        (ConfigSetting::OpenBaoRoleId, "fake-role-id"),
        (ConfigSetting::OpenBaoSecretIdFile, SECRET_ID_FILE),
        (ConfigSetting::OpenBaoChildTokenRole, "secrets-release"),
        (ConfigSetting::OpenBaoChildTokenPolicy, "secrets-release-read"),
        (ConfigSetting::TenantOwnersFile, TENANT_OWNERS_FILE),
        (ConfigSetting::ReleasePoliciesFile, RELEASE_POLICIES_FILE),
        (ConfigSetting::XkeySeed, &format!("env://{SEED_VARIABLE}")),
        (ConfigSetting::AuditTenant, "acme"),
        (ConfigSetting::AuditProject, "platform"),
        (ConfigSetting::AuditInstance, "secrets-0"),
        (ConfigSetting::InvalidationStreamReplicas, "1"),
    ] {
        env.set(setting.env(), value);
    }
    env.set(SEED_VARIABLE, XKey::new().seed().unwrap());
    env
}

fn files(tenant: &str) -> Arc<MemFs> {
    let fs = Arc::new(MemFs::new());
    fs.insert(TENANT_OWNERS_FILE, format!("[tenants]\n\"{tenant}\" = [\"{OWNER}\"]\n"));
    fs.insert(RELEASE_POLICIES_FILE, RELEASE_POLICIES);
    fs.insert(SECRET_ID_FILE, format!("{SECRET_ID}\n"));
    fs
}

/// A release subject any tenant's `billing-runner` could call.
fn release_subject() -> String {
    format!(
        "{}.secrets.v1.service.billing-runner.SecretExchangeService.ResolveForRelease",
        KeyPair::new_account().public_key()
    )
}

fn service(nats: &str, openbao: &str) -> SecretsService {
    service_in(&environment(nats, openbao))
}

fn service_in(env: &InMemoryEnv) -> SecretsService {
    service_for(env, &KeyPair::new_account().public_key())
}

/// The service deployed with `tenant` holding [`OWNER`].
fn service_for(env: &InMemoryEnv, tenant: &str) -> SecretsService {
    service_reading(env, &files(tenant))
}

/// The service started on `fs`, which the test keeps so it can change the
/// files the service reads after it started.
fn service_reading(env: &InMemoryEnv, fs: &Arc<MemFs>) -> SecretsService {
    let config = ServiceConfig::resolve(&ServiceArgs::default(), env, fs.as_ref()).unwrap();
    let sources = ReleaseSources::load(&config, env, fs).unwrap();
    SecretsService::new(config, sources)
}

/// Waits until a release request reaches the service, failing the test if it
/// does not serve within [`SERVING_WITHIN`].
async fn until_serving(caller: &async_nats::Client) {
    until_subject_serves(caller, &release_subject()).await;
}

async fn until_subject_serves(caller: &async_nats::Client, subject: &str) {
    tokio::time::timeout(SERVING_WITHIN, async {
        loop {
            match caller.request(subject.to_owned(), Bytes::new()).await {
                Ok(_) => return,
                Err(error) if error.kind() == RequestErrorKind::NoResponders => {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => panic!("the endpoint did not answer: {error}"),
            }
        }
    })
    .await
    .expect("the service did not start serving the endpoint");
}

/// Runs the service until it returns, failing the test if it is still running
/// after [`REFUSED_WITHIN`].
async fn refusal(service: SecretsService) -> SecretsServiceError {
    tokio::time::timeout(REFUSED_WITHIN, service.run(CancellationToken::new()))
        .await
        .expect("the service started instead of refusing to")
        .unwrap_err()
}

struct DeniedStage;

impl StageAuthority for DeniedStage {
    async fn admit(&self, _: &StageCaller, _: &AuthorizationAttemptRef) -> Result<AttemptStageFacts, StageError> {
        Err(StageError::Denied)
    }

    async fn activation(&self, _: &StagePromotionProtection) -> Result<Option<CommittedActivation>, StageError> {
        Err(StageError::Denied)
    }
}

impl StageMaterial for DeniedStage {
    async fn promote(&self, _: StageMaterialPromotion) -> Result<PromotedStageMaterial, StageError> {
        Err(StageError::Denied)
    }

    async fn destroy(&self, _: &SecretVersionRef) -> Result<(), StageError> {
        Err(StageError::Denied)
    }
}

impl AuthorizationCodeStage for DeniedStage {
    type Error = StageError;

    async fn stage(&self, _: StageAuthorizationCodeRequest) -> Result<StagedAuthorizationCode, Self::Error> {
        Err(StageError::Denied)
    }

    async fn staged(&self, _: &AuthorizationAttemptRef) -> Result<Option<StagedAuthorizationCode>, Self::Error> {
        Err(StageError::Denied)
    }

    fn classify(&self, _: &Self::Error) -> StageFailure {
        StageFailure::KeyDenied
    }
}

struct NoProvider;

impl AuthorizationCodeEffect for NoProvider {
    async fn exchange(&self, _: AuthorizationCodeEffectRequest) -> Result<ProviderTokens, ProviderGrantError> {
        panic!("startup and admission tests must not reach the provider effect");
    }
}

#[tokio::test]
async fn composed_connector_requires_the_exchange_journal_and_identity_registry_and_stops_cleanly() {
    let server = JetStreamTestServer::start().await;
    let restore = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = fake_openbao().await;
    server
        .jetstream()
        .await
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: CAPSULE_BUCKET.to_owned(),
            max_age: CAPSULE_BUCKET_MIN_MAX_AGE,
            ..Default::default()
        })
        .await
        .unwrap();
    let fence = RestoreFence::new(
        restore
            .jetstream()
            .await
            .create_key_value(async_nats::jetstream::kv::Config {
                bucket: RESTORE_FENCE_BUCKET.to_owned(),
                ..Default::default()
            })
            .await
            .unwrap(),
    );
    fence.advance().await.unwrap();
    let custody_key = XKey::new();
    let seed = SecretString::new(custody_key.seed().unwrap()).unwrap();
    let cipher = CapsuleCipher::from_service_seed(&seed).unwrap();
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let broker_key = XKey::new();
    let broker_seed = SecretString::new(broker_key.seed().unwrap()).unwrap();
    let capsule_broker =
        CapsuleCaller::from_registered_service(tenant.clone(), RuntimeServiceId::new("broker").unwrap());
    let parent = CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(
            ProjectResourceParent {
                project_id: ProjectId {
                    value: OWNER.to_owned(),
                }
                .into(),
            },
        ))),
    };
    let history = CredentialHistoryStoreConfig::new(parent);
    let env = environment(server.address(), &openbao);
    env.set(SEED_VARIABLE, seed.as_str());
    let run = |shutdown| {
        let broker = NativeBroker::new(BrokerStoreConfig::default(), fence.clone(), StaticTenantOwners::new());
        let custody = NativeCustody::new(
            history.clone(),
            NativeCustodyPorts {
                stage_authority: DeniedStage,
                stage_material: DeniedStage,
                account_identity_authority: UnavailableAccountIdentityAuthority::new(
                    AccountIdentityAuthorityOwner::AuthorizationAttemptSource,
                ),
                account_identity_keys: UnavailableAccountIdentityKeys,
                account_identity_probe_sealer: XkeyAccountIdentityProbeSealer::from_xkey(XKey::new()),
                account_identity_clock: SystemClock,
                caller_policy: UnavailableCapsuleRegistry,
            },
        );
        let exchange = NativeCodeExchange {
            admission: AuthorizationCodeAdmissionVerifier::new(
                UnavailableFacts,
                UnavailableFacts,
                UnavailableFacts,
                SystemClock,
            ),
            code_opener: XkeySealedCodeOpener::from_seed(&seed).unwrap(),
            verifier_opener: XkeySealedVerifierOpener::from_seed(
                &broker_seed,
                RequesterXkey::parse(&custody_key.public_key()).unwrap(),
            )
            .unwrap(),
            state_binder: UnavailableFacts,
            effects: NoProvider,
            stage: DeniedStage,
            capsule_broker: capsule_broker.clone(),
            capsule_reply_key: RequesterXkey::parse(&broker_key.public_key()).unwrap(),
        };
        service_in(&env).run_with_native_connector_exchange(
            broker,
            |_, _| async {
                Ok(NativeBrokerPorts {
                    admission: NativeAdmission::new(
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                    ),
                    custody_admission: UnavailableFacts,
                    material: UnavailableFacts,
                    key_policy: UnavailableFacts,
                })
            },
            RegisteredCapsuleAdmission::new(UnavailableCapsuleRegistry),
            cipher.clone(),
            custody,
            exchange,
            shutdown,
        )
    };
    let shutdown = CancellationToken::new();
    let error = tokio::time::timeout(STOPPED_WITHIN, Box::pin(run(shutdown.clone())))
        .await
        .expect("the connector service kept running without its exchange journal")
        .unwrap_err();
    assert!(matches!(
        error,
        SecretsServiceError::NativeCodeExchange(NativeCodeExchangeError::Journal(_))
    ));
    server
        .jetstream()
        .await
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: EXCHANGE_JOURNAL_BUCKET.to_owned(),
            max_age: EXCHANGE_JOURNAL_MIN_MAX_AGE,
            ..Default::default()
        })
        .await
        .unwrap();

    let error = tokio::time::timeout(STOPPED_WITHIN, Box::pin(run(shutdown.clone())))
        .await
        .expect("the connector service kept running after custody startup failed")
        .unwrap_err();
    assert!(matches!(
        error,
        SecretsServiceError::NativeCustody(NativeCustodyError::IdentityRegistry(_))
    ));
    assert!(
        !shutdown.is_cancelled(),
        "route failure should stop only the service's child tasks"
    );

    server
        .jetstream()
        .await
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: ACCOUNT_IDENTITY_REGISTRY_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let running = tokio::spawn(Box::pin(run(shutdown.clone())));
    let caller = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.connections"))
        .connect(server.address())
        .await
        .unwrap();
    until_serving(&caller).await;
    for method in [
        "GetStagedTokenBundle",
        "GetAccountIdentityReceipt",
        "ExchangeAuthorizationCode",
    ] {
        let subject = format!("{tenant}.secrets.v1.service.connections.SecretExchangeService.{method}");
        until_subject_serves(&caller, &subject).await;
    }
    shutdown.cancel();
    tokio::time::timeout(STOPPED_WITHIN, running)
        .await
        .expect("the connector service did not stop on shutdown")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn nats_settings_the_connection_cannot_use_refuse_to_start() {
    let (openbao, _openbao) = fake_openbao().await;
    let env = environment(UNREACHABLE_NATS, &openbao);
    env.set(ConfigSetting::NatsCreds.env(), MISSING_CREDS_FILE);

    let refused = refusal(service_in(&env)).await;

    assert!(
        matches!(
            refused,
            SecretsServiceError::Connect(ConnectError::InvalidCredentials(_))
        ),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_nats_server_that_cannot_be_reached_refuses_to_start() {
    let (openbao, _openbao) = fake_openbao().await;

    let refused = refusal(service(UNREACHABLE_NATS, &openbao)).await;

    assert!(
        matches!(refused, SecretsServiceError::CredentialStream { .. }),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_service_told_to_stop_while_nats_cannot_be_reached_stops_cleanly() {
    let (openbao, _openbao) = fake_openbao().await;
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    tokio::time::timeout(STOPPED_WITHIN, service(UNREACHABLE_NATS, &openbao).run(shutdown))
        .await
        .expect("the service waited for the credential stream lookup instead of stopping")
        .unwrap();
}

#[tokio::test]
async fn a_credential_stream_that_does_not_exist_refuses_to_start() {
    let server = JetStreamTestServer::start().await;
    let (openbao, _openbao) = fake_openbao().await;

    let refused = refusal(service(server.address(), &openbao)).await;

    let SecretsServiceError::CredentialStream { stream, .. } = refused else {
        panic!("a missing credential stream was refused as {refused:?}");
    };
    assert_eq!(stream.as_str(), CREDENTIAL_STREAM);
}

#[tokio::test]
async fn static_only_service_requires_model_access_history_and_serves_without_ingress_or_invalidation_streams() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let context = server.jetstream().await;
    let (openbao, _openbao) = fake_openbao().await;
    let env = environment(server.address(), &openbao);
    let tenant = KeyPair::new_account().public_key();
    let fs = files(&tenant);
    fs.insert(
        RELEASE_POLICIES_FILE,
        format!("{RELEASE_POLICIES}static_secret = true\n"),
    );
    let history = "MODEL_ACCESS_CREDENTIALS";

    let refused = refusal(service_reading(&env, &fs)).await;
    assert!(matches!(refused, SecretsServiceError::StaticHistory(_)), "{refused:?}");
    assert!(
        context
            .get_stream(history)
            .await
            .as_ref()
            .is_err_and(is_get_stream_not_found)
    );

    context
        .create_stream(stream::Config {
            name: history.to_owned(),
            subjects: vec!["model-access.events.credentials.>".to_owned()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();

    let shutdown = CancellationToken::new();
    let running = tokio::spawn(service_reading(&env, &fs).run(shutdown.clone()));
    let subject = format!("{tenant}.secrets.v1.service.billing-runner.SecretExchangeService.ResolveForRelease");
    until_subject_serves(&server.client().await, &subject).await;
    shutdown.cancel();
    tokio::time::timeout(STOPPED_WITHIN, running)
        .await
        .expect("static-only release service did not stop")
        .unwrap()
        .unwrap();
    for name in [CREDENTIAL_STREAM, INVALIDATION_STREAM] {
        assert!(
            context
                .get_stream(name)
                .await
                .as_ref()
                .is_err_and(is_get_stream_not_found),
            "static-only service created {name}"
        );
    }
}

#[tokio::test]
async fn an_invalidation_stream_that_does_not_exist_refuses_to_start_without_creating_it() {
    let server = JetStreamTestServer::start().await;
    create_credential_stream(&server).await;
    let (openbao, _openbao) = fake_openbao().await;

    let refused = refusal(service(server.address(), &openbao)).await;

    let SecretsServiceError::InvalidationStream(source) = refused else {
        panic!("a missing invalidation stream was refused as {refused:?}");
    };
    assert!(is_get_stream_not_found(&source), "{source:?}");
    let lookup = server.jetstream().await.get_stream(INVALIDATION_STREAM).await;
    assert!(
        lookup.as_ref().is_err_and(is_get_stream_not_found),
        "the service created the invalidation stream it only checks"
    );
}

#[tokio::test]
async fn an_invalidation_stream_that_lets_a_notice_be_deleted_refuses_to_start() {
    let server = JetStreamTestServer::start().await;
    create_credential_stream(&server).await;
    create_invalidation_stream(
        &server,
        stream::Config {
            deny_delete: false,
            ..InvalidationStream::config(NonZeroUsize::MIN)
        },
    )
    .await;
    let (openbao, _openbao) = fake_openbao().await;

    let refused = refusal(service(server.address(), &openbao)).await;

    assert!(
        matches!(
            refused,
            SecretsServiceError::InvalidationStreamMismatch(InvalidationStreamMismatchError::DenyDelete)
        ),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_invalidation_stream_with_fewer_replicas_than_configured_refuses_to_start() {
    let server = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = fake_openbao().await;
    let env = environment(server.address(), &openbao);
    env.set(ConfigSetting::InvalidationStreamReplicas.env(), "3");

    let refused = refusal(service_in(&env)).await;

    assert!(
        matches!(
            refused,
            SecretsServiceError::InvalidationStreamMismatch(InvalidationStreamMismatchError::Replicas)
        ),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_openbao_that_refuses_the_login_keeps_the_service_out_of_the_queue_group_until_it_stops() {
    let server = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, attempted, _openbao) = sealed_openbao().await;
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(service(server.address(), &openbao).run(shutdown.clone()));

    tokio::time::timeout(SERVING_WITHIN, attempted.notified())
        .await
        .expect("the service never tried to log in to OpenBao");
    let unanswered = server
        .client()
        .await
        .request(release_subject(), Bytes::new())
        .await
        .expect_err("the service joined the queue group before OpenBao accepted its login");
    assert_eq!(unanswered.kind(), RequestErrorKind::NoResponders);
    assert!(
        !running.is_finished(),
        "the service gave up instead of retrying the login"
    );
    shutdown.cancel();

    tokio::time::timeout(STOPPED_WITHIN, running)
        .await
        .expect("the service did not stop while it retried the login")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_secret_id_file_removed_after_startup_keeps_the_service_out_of_the_queue_group_until_it_is_provisioned() {
    let events = CapturedEvents::new();
    let _capture = events.install(LevelFilter::WARN);
    let server = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = openbao_accepting(ROTATED_SECRET_ID).await;
    let fs = files(&KeyPair::new_account().public_key());
    let service = service_reading(&environment(server.address(), &openbao), &fs);
    fs.remove(Path::new(SECRET_ID_FILE));
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(service.run(shutdown.clone()));
    let caller = server.client().await;

    tokio::time::timeout(SERVING_WITHIN, async {
        while !events
            .events()
            .iter()
            .any(|event| event.message() == Some(SECRET_ID_RETRYING))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the service never tried to read the secret id file again");
    let unanswered = caller
        .request(release_subject(), Bytes::new())
        .await
        .expect_err("the service joined the queue group without a login");
    assert_eq!(unanswered.kind(), RequestErrorKind::NoResponders);
    fs.insert(SECRET_ID_FILE, format!("{ROTATED_SECRET_ID}\n"));
    until_serving(&caller).await;
    shutdown.cancel();

    tokio::time::timeout(STOPPED_WITHIN, running)
        .await
        .expect("the service did not stop when told to")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_service_logs_in_with_the_secret_id_its_file_holds_when_it_logs_in() {
    let server = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = openbao_accepting(ROTATED_SECRET_ID).await;
    let fs = files(&KeyPair::new_account().public_key());
    let service = service_reading(&environment(server.address(), &openbao), &fs);
    fs.insert(SECRET_ID_FILE, format!("{ROTATED_SECRET_ID}\n"));
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(service.run(shutdown.clone()));

    until_serving(&server.client().await).await;
    shutdown.cancel();

    tokio::time::timeout(STOPPED_WITHIN, running)
        .await
        .expect("the service did not stop when told to")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn the_service_serves_releases_until_it_is_told_to_stop() {
    let events = CapturedEvents::new();
    let _capture = events.install(LevelFilter::INFO);
    let server = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = fake_openbao().await;
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(service(server.address(), &openbao).run(shutdown.clone()));

    until_serving(&server.client().await).await;
    shutdown.cancel();

    tokio::time::timeout(STOPPED_WITHIN, running)
        .await
        .expect("the service did not stop when told to")
        .unwrap()
        .unwrap();
    let serving = events
        .events()
        .into_iter()
        .find(|event| event.message() == Some(SERVING))
        .expect("the service did not log that it serves releases");
    assert_eq!(serving.field("credential_stream"), Some(CREDENTIAL_STREAM));
    assert_eq!(
        serving.field("admission_limit"),
        Some(AdmissionLimit::default().get().to_string().as_str())
    );
}

#[tokio::test]
async fn a_missing_protected_capsule_bucket_prevents_native_startup() {
    let server = JetStreamTestServer::start().await;
    let restore = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = fake_openbao().await;
    let bucket = restore
        .jetstream()
        .await
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: "TEST_BROKER_RESTORE_FENCE".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let broker = NativeBroker::new(
        BrokerStoreConfig::default(),
        RestoreFence::new(bucket),
        StaticTenantOwners::new(),
    );
    let seed = SecretString::new(XKey::new().seed().unwrap()).unwrap();
    let capsule_cipher = CapsuleCipher::from_service_seed(&seed).unwrap();

    let error = tokio::time::timeout(
        SERVING_WITHIN,
        service(server.address(), &openbao).run_with_native_broker_and_capsules(
            broker,
            |_, _| async {
                Ok(NativeBrokerPorts {
                    admission: NativeAdmission::new(
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                        UnavailableFacts,
                    ),
                    custody_admission: UnavailableFacts,
                    material: UnavailableFacts,
                    key_policy: UnavailableFacts,
                })
            },
            RegisteredCapsuleAdmission::new(StaticCapsuleRegistry::default()),
            capsule_cipher,
            CancellationToken::new(),
        ),
    )
    .await
    .unwrap()
    .unwrap_err();

    assert!(matches!(
        error,
        SecretsServiceError::Capsule(CapsuleServerError::Store(_))
    ));
    assert!(
        server
            .jetstream()
            .await
            .get_stream(&BrokerStoreConfig::default().acquisition_stream)
            .await
            .is_err_and(|error| is_get_stream_not_found(&error))
    );
}

#[tokio::test]
async fn a_service_told_to_stop_before_it_serves_stops_cleanly() {
    let server = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = fake_openbao().await;
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    tokio::time::timeout(STOPPED_WITHIN, service(server.address(), &openbao).run(shutdown))
        .await
        .expect("the service did not stop when told to")
        .unwrap();
}

#[tokio::test]
async fn a_revocation_appended_while_the_service_runs_reaches_its_holder_as_one_notice() {
    let server = JetStreamTestServer::start().await;
    create_streams(&server).await;
    let (openbao, _openbao) = fake_openbao().await;
    let tenant = KeyPair::new_account().public_key();
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(service_for(&environment(server.address(), &openbao), &tenant).run(shutdown.clone()));
    let jetstream = server.jetstream().await;
    let credentials = jetstream.get_stream(CREDENTIAL_STREAM).await.unwrap();
    // The publisher reads only the events appended after its durable exists.
    tokio::time::timeout(SERVING_WITHIN, async {
        while credentials.consumer_info(INVALIDATION_PUBLISHER_DURABLE).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the service never started reading the credential stream");
    let identity = CredentialIdentity::derive(
        CredentialScope::source(CredentialOwnerId::new(OWNER).unwrap(), SourceKind::GitHub),
        CredentialKind::WebhookSecret,
    );
    let revoked = v1::CredentialEvent {
        event: Some(
            revoked_to_proto(&CredentialRef::new(
                identity.clone(),
                CredentialVersion::new(1).unwrap(),
            ))
            .into(),
        ),
    };
    // Appended the way the credential store appends, which every event it
    // records carries.
    let mut headers = HeaderMap::new();
    headers.insert(NATS_MESSAGE_ID, Uuid::new_v4().to_string());
    headers.insert(TROGON_EVENT_TYPE, revoked.event_type().unwrap());
    let event_subject = credential_event_subject(&identity.key()).unwrap();
    let appended = jetstream
        .publish_with_headers(
            event_subject.as_str().to_owned(),
            headers,
            EventEncode::encode(&revoked).unwrap().into(),
        )
        .await
        .unwrap()
        .await
        .unwrap();
    let mut invalidations = jetstream.get_stream(INVALIDATION_STREAM).await.unwrap();
    let notice_subject = format!("secrets.invalidation.v1.{tenant}.{OWNER}.{}", identity.id());

    let notice = tokio::time::timeout(SERVING_WITHIN, async {
        loop {
            match invalidations.get_last_raw_message_by_subject(&notice_subject).await {
                Ok(notice) => return notice,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await
    .expect("the revocation never reached its holder");
    shutdown.cancel();
    tokio::time::timeout(STOPPED_WITHIN, running)
        .await
        .expect("the service did not stop when told to")
        .unwrap()
        .unwrap();

    // Destructured without `..`, so a field added to the contract stops this
    // test compiling until someone decides whether it could hold a value.
    let ReleaseInvalidated {
        credential,
        reason,
        occurred_at,
        source_sequence,
    } = ReleaseInvalidated::decode_from_slice(&notice.payload).unwrap();
    let CredentialAddress {
        credential_id,
        owner_id,
    } = credential.into_option().unwrap();
    assert_eq!(credential_id, identity.id().to_string());
    assert_eq!(owner_id, OWNER);
    assert_eq!(
        reason.as_known(),
        Some(ReleaseInvalidationReason::RELEASE_INVALIDATION_REASON_REVOKED)
    );
    let stored = credentials.get_raw_message(appended.sequence).await.unwrap();
    let occurred_at = occurred_at.into_option().unwrap();
    assert_eq!(
        (occurred_at.seconds, occurred_at.nanos),
        (
            stored.time.unix_timestamp(),
            i32::try_from(stored.time.nanosecond()).unwrap()
        )
    );
    assert_eq!(source_sequence, appended.sequence);
    assert_eq!(invalidations.info().await.unwrap().state.messages, 1);
}

#[cfg(feature = "connector-authority")]
#[tokio::test]
async fn personal_gateway_refuses_disabled_broker_before_opening_provider_or_custody() {
    #[derive(Clone)]
    struct Unreachable;
    impl ActionAuthority for Unreachable {
        fn action_facts(
            &self,
            _: &AdminContext,
            _: AdminAction,
            _: &AdminParent,
        ) -> Result<AuthorityFacts, AuthorityError> {
            panic!("disabled broker queried project authority")
        }
    }
    impl StagePromotionContextSource for Unreachable {
        async fn promotion_context(
            &self,
            _: &StageMaterialPromotion,
        ) -> Result<StagePromotionContext, StageMaterialAdapterError> {
            panic!("disabled broker tried to promote a grant")
        }

        async fn destroy_context(
            &self,
            _: &SecretVersionRef,
        ) -> Result<StageDestroyContext, StageMaterialAdapterError> {
            panic!("disabled broker tried to destroy a grant")
        }
    }

    let tenant = KeyPair::new_account().public_key();
    let route = NativeConnectorExchangeRoute {
        tenant: TenantAccount::parse(&tenant).unwrap(),
        parent: ProjectResourceParent {
            project_id: ProjectId { value: OWNER.into() }.into(),
        },
        provider_app: Default::default(),
    };
    let service = service_for(&environment(UNREACHABLE_NATS, "http://127.0.0.1:1"), &tenant);
    let running = service.run_with_gateway_public_oauth(
        route,
        Arc::new(Unreachable),
        Unreachable,
        XkeyAccountIdentityProbeSealer::from_xkey(XKey::new()),
        ValidityPolicy::new(Duration::from_secs(3600), Duration::from_secs(30)),
        CancellationToken::new(),
    );
    assert!(matches!(
        Box::pin(running).await,
        Err(SecretsServiceError::BrokerStartup(
            BrokerStartupError::GatewayBrokerDisabled
        ))
    ));
}

#[cfg(feature = "connector-authority")]
#[tokio::test]
async fn stored_workload_oauth_refuses_disabled_broker_before_connecting() {
    let tenant = KeyPair::new_account().public_key();
    let service = service_for(&environment(UNREACHABLE_NATS, "http://127.0.0.1:1"), &tenant);
    let result = Box::pin(service.run_with_configured_workload_oauth(CancellationToken::new())).await;
    assert!(matches!(
        result,
        Err(SecretsServiceError::BrokerStartup(
            BrokerStartupError::WorkloadOAuthBrokerDisabled
        ))
    ));
}
