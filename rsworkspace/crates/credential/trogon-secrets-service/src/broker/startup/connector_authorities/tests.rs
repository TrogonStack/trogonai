use std::num::NonZeroUsize;
use std::time::{Duration, SystemTime};

use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use trogon_connection_audit::provision_connection_audit_stream;
use trogon_connection_audit::relay_journal::{RESTORE_FENCE_BUCKET, RestoreFence, protected_relay_stream_config};
use trogon_connector_control::consent_redirect::AuthorizationMetadataSource;
use trogon_key_custody::openbao_binding_validation::{
    OpenBaoRegistrationTokenSource, OpenBaoRegistrationTransport, StaticJwtCredential,
};
use trogon_key_custody::{KEY_CUSTODY_STREAM, KeyCustodyStores, StaticOpenBaoToken};
use trogon_key_management_openbao::{PublicEgress, SystemDnsResolver};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::env::InMemoryEnv;
use trogon_std::fs::MemFs;
use trogonai_proto::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, ConnectionId, ConnectionRef, InvocationId, PrincipalId,
    ProjectResourceParent, ProviderAccountClaimId, credential_resource_parent,
};
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::v1alpha1::AcquisitionId;

use super::super::{NativeConnectorExchangeInputs, NativeConnectorExchangeRoute};
use super::*;
use crate::AdmissionLimit;
use crate::RequesterXkey;
use crate::account_identity::{ACCOUNT_IDENTITY_REGISTRY_BUCKET, XkeyAccountIdentityProbeSealer};
use crate::account_identity::{
    AccountIdentityKey, FingerprintBoundary, FingerprintInput, IdentityAppBoundary, IdentityOwner, KeyError,
    ProviderIdentityTuple, RegistryScope,
};
use crate::authorization_code_custody::ConnectorAttemptReader;
use crate::authorization_code_custody::SealedVerifierOpener as _;
use crate::authorization_code_custody::{
    AuthorizationCodeStage, StageAuthorizationCodeRequest, StageFailure, StagedAuthorizationCode,
};
use crate::broker::BrokerStores;
use crate::broker::admission::{
    AccountClaimQuery, AccountClaimSource, ConnectionHistory, GrantHistory, InvocationEvidenceSource, InvocationQuery,
    SessionEgressContext, SessionEgressContextSource, SessionEgressQuery, UnavailableFacts,
};
use crate::broker::executor_authority::jetstream::executor_registration_stream_config;
use crate::broker::executor_authority::{AuthoritativeExecutorRegistration, ExecutorProjectScope};
use crate::broker::ports::AdmissionContext;
use crate::broker::store::{
    BrokerStoreConfig, RESTORE_FENCE_BUCKET as BROKER_RESTORE_BUCKET, RestoreFence as BrokerRestoreFence,
};
use crate::broker_credential_history::CREDENTIAL_HISTORY_STREAM;
use crate::broker_credential_history::CredentialHistoryStoreConfig;
use crate::broker_material::UnavailableClientAuthentication;
use crate::capsule::{CapsuleAdmission, CapsuleCaller, CapsuleScope};
use crate::capsule::{CapsuleRegistryError, CapsuleServiceRegistry};
use crate::oauth_state::{OAuthStateAudience, OAuthStateClaims};
use crate::provider_app_client_authentication::UnavailableCodeExchangeAuthenticationContext;
use crate::provider_grants::{ProviderGrantEffects, ReqwestProviderHttp};
use crate::stage_custody::material_adapter::StageMetadata as _;
use crate::stage_custody::{
    PromotedStageMaterial, StageAuthority, StageCaller, StageError, StageMaterial, StageMaterialAdapterError,
    StageMaterialPromotion, StageMethod, StageWriteContextSource, StagedStoreAssignmentSource,
};
use crate::{SealedValue, TenantAccount, XkeySealer};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa_types::google::protobuf::Timestamp;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::CredentialOwnerId;
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{Event, EventEncode, EventId, EventType, Headers};
use trogon_service_config::SecretReference;
use trogon_session_plan::{
    AgentConfigurationArtifactStoreConfig, AgentConfigurationArtifactStoreError, AgentConfigurationArtifactWriter,
    provision_agent_configuration_artifact_stream,
};
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionHistoryError, AgentRevisionReadError,
    AgentRevisionStreamId, provision_agent_revision_history_stream, wire::agent,
};
use trogon_std::SecretString;
use trogonai_proto::connections::authorization_attempts::v1alpha1::{StateNonceId, StateSigningKeyVersion};
use trogonai_proto::connections::types::v1alpha1::ProviderSubjectKind;
use trogonai_proto::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ProviderAppId, ProviderAppParent, ProviderAppRef,
    provider_app_parent,
};
use trogonai_proto::secrets::v1alpha1::SecretVersionRef;

const GRANTS: &str = "CONNECTOR_GRANTS_TEST";
const PERMITS: &str = "CONNECTOR_PERMITS_TEST";
const RELAY: &str = "CONNECTOR_RELAY_TEST";
const OWNERS: &str = "LIVE_OAUTH_OWNERS_TEST";
const EGRESS: &str = "SESSION_EGRESS_TEST";

struct UnavailableSessionContext;

impl SessionEgressContextSource for UnavailableSessionContext {
    async fn context(&self, _query: &SessionEgressQuery) -> Result<SessionEgressContext, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

fn config_file(history: &str, restore: &str) -> String {
    format!(
        r#"
[history_nats]
url = "{history}"
[relay_restore_nats]
url = "{restore}"
[locations]
audit_stream = "CONNECTION_AUDIT"
[locations.grants]
events_stream = "{GRANTS}"
snapshots_bucket = "GRANTS_SNAPSHOTS"
subject_prefix = "connection-grants"
[locations.permits]
events_stream = "{PERMITS}"
snapshots_bucket = "PERMITS_SNAPSHOTS"
subject_prefix = "connection-permissions"
[locations.relay]
events_stream = "{RELAY}"
snapshots_bucket = "RELAY_SNAPSHOTS"
subject_prefix = "relay.journal"
"#
    )
}

fn read_config(document: String) -> Result<ConnectorAuthorityConfig, ConnectorAuthoritiesError> {
    let fs = MemFs::new();
    let path = Path::new("/etc/trogon/connector-authorities.toml");
    fs.insert(path, document);
    let env = InMemoryEnv::new();
    env.set("NATS_TLS_DISABLED", "true");
    ConnectorAuthorityConfig::load(path, &fs, &env)
}

#[tokio::test]
async fn callback_startup_opens_only_the_registered_recipient() {
    let history = config_file("nats://history.example:4222", "nats://restore.example:4222");
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let service = XKey::new();
    let broker = XKey::new();
    let service_seed = SecretString::new(service.seed().unwrap()).unwrap();
    let service_sealer = XkeySealer::from_seed(&service_seed).unwrap();
    let document = format!(
        r#"{history}
[oauth_callbacks]
environment = "development"
[[oauth_callbacks.apps]]
scope = "platform"
app_id = "provider-app"
callback_uri = "https://console.example.invalid/oauth/callback"
[[oauth_callbacks.services]]
tenant = "{tenant}"
connections_service = "connector-control"
callback_sender_xkey = "{}"
broker_service = "secrets-broker"
broker_recipient_xkey = "{}"
broker_recipient_seed_file = "/test/broker-recipient.seed"
"#,
        XKey::new().public_key(),
        broker.public_key(),
    );
    let callbacks = read_config(document).unwrap().oauth_callbacks().unwrap();
    let fs = MemFs::new();
    let env = InMemoryEnv::new();
    let service_file = Path::new("/test/service.seed");
    let recipient_file = Path::new("/test/broker-recipient.seed");
    let service_reference = SecretReference::File(service_file.to_path_buf());
    fs.insert(service_file, service_seed.as_str());

    assert!(matches!(
        callbacks
            .open_capsules(&tenant, &service_reference, &service_sealer, &env, &fs)
            .await,
        Err(ConnectorAuthoritiesError::ReadCallbackRecipientKey(_))
    ));
    fs.insert(recipient_file, XKey::new().seed().unwrap());
    assert!(matches!(
        callbacks
            .open_capsules(&tenant, &service_reference, &service_sealer, &env, &fs)
            .await,
        Err(ConnectorAuthoritiesError::InvalidCallbackKeys)
    ));
    fs.insert(recipient_file, broker.seed().unwrap());
    fs.insert(service_file, XKey::new().seed().unwrap());
    assert!(matches!(
        callbacks
            .open_capsules(&tenant, &service_reference, &service_sealer, &env, &fs)
            .await,
        Err(ConnectorAuthoritiesError::InvalidCallbackKeys)
    ));
    fs.insert(service_file, service_seed.as_str());
    let capsules = callbacks
        .open_capsules(&tenant, &service_reference, &service_sealer, &env, &fs)
        .await
        .unwrap();
    assert_eq!(capsules.broker.service().as_str(), "secrets-broker");
    assert_eq!(capsules.broker_recipient.as_str(), broker.public_key());
    let sealed = SealedValue::new(
        service
            .seal(b"fixture-verifier", capsules.broker_recipient.key())
            .unwrap(),
    )
    .unwrap();
    let verifier = capsules.verifier_opener.open(&sealed).await.unwrap();
    assert!(verifier.as_str() == "fixture-verifier");
}

#[tokio::test]
async fn callback_startup_pins_the_exact_app_and_registered_service_keys() {
    let history = config_file("nats://history.example:4222", "nats://restore.example:4222");
    assert!(matches!(
        read_config(history.clone()).unwrap().oauth_callbacks(),
        Err(ConnectorAuthoritiesError::MissingOAuthCallbacks)
    ));
    let tenant_key = KeyPair::new_account().public_key();
    let callback_key = XKey::new().public_key();
    let broker_key = XKey::new().public_key();
    let document = format!(
        r#"{history}
[oauth_callbacks]
environment = "development"
[[oauth_callbacks.apps]]
scope = "project"
project_id = "app-project"
app_id = "provider-app"
callback_uri = "https://Console.example.invalid:8443/oauth/callback"
[[oauth_callbacks.services]]
tenant = "{tenant_key}"
connections_service = "connector-control"
callback_sender_xkey = "{callback_key}"
broker_service = "secrets-broker"
broker_recipient_xkey = "{broker_key}"
[[oauth_callbacks.state_rings]]
tenant = "{tenant_key}"
callback_host = "Console.example.invalid:8443"
current_version = 1
[[oauth_callbacks.state_rings.keys]]
version = 1
activated_at = 1
material_file = "/test/oauth-state.key"
"#
    );
    let pinned = read_config(document.clone()).unwrap().oauth_callbacks().unwrap();
    let mut app = ProviderAppRef {
        provider_app_id: ProviderAppId {
            value: "provider-app".into(),
        }
        .into(),
        resource_parent: ProviderAppParent {
            scope: Some(provider_app_parent::Scope::Project(Box::new(ProjectResourceParent {
                project_id: ProjectId {
                    value: "app-project".into(),
                }
                .into(),
            }))),
        }
        .into(),
    };
    let callback = pinned.metadata.authorization_metadata(&app).await.unwrap();
    assert_eq!(callback.environment, "development");
    assert_eq!(
        callback.callback_uri,
        "https://Console.example.invalid:8443/oauth/callback"
    );
    let tenant = crate::TenantAccount::parse(&tenant_key).unwrap();
    let fs = MemFs::new();
    let key_file = Path::new("/test/oauth-state.key");
    assert!(matches!(
        pinned.state_ring(&tenant, &app, &fs).await,
        Err(ConnectorAuthoritiesError::ReadOAuthStateKey(_))
    ));
    fs.insert(key_file, URL_SAFE_NO_PAD.encode([0_u8; 31]));
    assert!(matches!(
        pinned.state_ring(&tenant, &app, &fs).await,
        Err(ConnectorAuthoritiesError::InvalidOAuthStateKey)
    ));
    fs.insert(key_file, URL_SAFE_NO_PAD.encode([0_u8; 32]));
    let ring = pinned.state_ring(&tenant, &app, &fs).await.unwrap();
    let claims = OAuthStateClaims {
        attempt_id: AuthorizationAttemptId {
            value: "attempt".into(),
        },
        nonce_id: StateNonceId { value: "nonce".into() },
        audience: OAuthStateAudience {
            environment: callback.environment,
            callback_host: "Console.example.invalid:8443".into(),
        },
        expires_at: Timestamp {
            seconds: i64::try_from(SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs()).unwrap() + 60,
            ..Default::default()
        },
        signing_key_version: StateSigningKeyVersion { value: 1 },
    };
    let state = ring.sign(claims.clone()).unwrap();
    let verified = ring.verify(&state).unwrap().unwrap();
    assert_eq!(verified.attempt_id, claims.attempt_id);
    assert_eq!(verified.audience, claims.audience);
    let unknown = crate::TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    assert!(matches!(
        pinned.state_ring(&unknown, &app, &fs).await,
        Err(ConnectorAuthoritiesError::MissingOAuthStateRing)
    ));
    app.resource_parent = ProviderAppParent {
        scope: Some(provider_app_parent::Scope::Platform(Box::default())),
    }
    .into();
    assert!(pinned.metadata.authorization_metadata(&app).await.is_err());
    assert!(matches!(
        pinned.state_ring(&tenant, &app, &fs).await,
        Err(ConnectorAuthoritiesError::MissingOAuthStateRing)
    ));

    let connector = pinned.services.connections_service(&tenant).await.unwrap();
    assert_eq!(connector.service().as_str(), "connector-control");
    assert_eq!(
        connector.callback_sender_xkey(),
        Some(&RequesterXkey::parse(&callback_key).unwrap())
    );
    let broker = pinned.services.broker(&tenant).await.unwrap();
    assert_eq!(broker.service().as_str(), "secrets-broker");
    assert_eq!(broker.recipient_xkey(), &RequesterXkey::parse(&broker_key).unwrap());
    assert_eq!(
        pinned.services.connections_service(&unknown).await,
        Err(CapsuleRegistryError::NotFound)
    );

    let invalid_uri = document.replace("https://Console.example.invalid", "http://Console.example.invalid");
    assert!(matches!(
        read_config(invalid_uri),
        Err(ConnectorAuthoritiesError::InvalidOAuthCallbacks)
    ));
}

#[test]
fn onboarding_preflight_requires_callback_configuration() {
    let result = read_config(config_file(
        "nats://history.example:4222",
        "nats://restore.example:4222",
    ))
    .unwrap()
    .require_onboarding_configuration();
    assert!(matches!(result, Err(ConnectorAuthoritiesError::MissingOAuthCallbacks)));
}

#[test]
fn onboarding_preflight_requires_a_probe_worker_registration() {
    let tenant = KeyPair::new_account().public_key();
    let callback_sender = XKey::new().public_key();
    let broker_recipient = XKey::new().public_key();
    let document = format!(
        r#"{}
[oauth_callbacks]
environment = "development"
[[oauth_callbacks.apps]]
scope = "platform"
app_id = "provider-app"
callback_uri = "https://console.example.invalid/oauth/callback"
[[oauth_callbacks.services]]
tenant = "{tenant}"
connections_service = "connector-control"
callback_sender_xkey = "{callback_sender}"
broker_service = "secrets-broker"
broker_recipient_xkey = "{broker_recipient}"
"#,
        config_file("nats://history.example:4222", "nats://restore.example:4222")
    );
    let result = read_config(document).unwrap().require_onboarding_configuration();
    assert!(matches!(
        result,
        Err(ConnectorAuthoritiesError::InvalidIdentityProbeWorker)
    ));
}

#[test]
fn opens_stage_authority_only_for_a_registered_tenant_and_provisioned_histories() {
    let fixture = "broker::startup::connector_authorities::tests::configured_native_custody_fixture";
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", fixture, "--ignored"])
        .output()
        .unwrap();
    assert!(result.status.success(), "custody fixture exited with {}", result.status);
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
}

#[tokio::test]
#[ignore = "run in a subprocess so a startup stack overflow is reported by the parent"]
async fn configured_native_custody_fixture() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let history = server.jetstream().await;
    let document = config_file(server.address(), "nats://restore.example:4222");
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let other = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let broker_key = XKey::new();
    let probe_key = XKey::new().public_key();
    let parent = ProjectResourceParent {
        project_id: ProjectId {
            value: "project".into(),
        }
        .into(),
    };
    let document = format!(
        r#"{document}
[oauth_callbacks]
environment = "development"
[[oauth_callbacks.apps]]
scope = "platform"
app_id = "provider-app"
callback_uri = "https://console.example.invalid/oauth/callback"
[[oauth_callbacks.services]]
tenant = "{tenant}"
connections_service = "connector-control"
callback_sender_xkey = "{}"
broker_service = "secrets-broker"
broker_recipient_xkey = "{}"
broker_recipient_seed_file = "/fixture/broker.seed"
[[oauth_callbacks.services]]
tenant = "{other}"
connections_service = "connector-control"
callback_sender_xkey = "{}"
broker_service = "secrets-broker"
broker_recipient_xkey = "{}"
[[oauth_callbacks.state_rings]]
tenant = "{tenant}"
callback_host = "console.example.invalid"
current_version = 1
[[oauth_callbacks.state_rings.keys]]
version = 1
activated_at = 1
material_file = "/fixture/state.key"
[[oauth_callbacks.identity_probe_workers]]
tenant = "{tenant}"
service = "identity-probe"
sender_xkey = "{probe_key}"
[token_set_material.read]
role = "stage-read"
policy = "stage-read"
[token_set_material.write]
role = "stage-write"
policy = "stage-write"
[[token_set_material.staged_owners]]
tenant = "{tenant}"
project = "project"
owner = "stage-owner"
[locations.authorization_attempts]
events_stream = "AUTHORIZATION_ATTEMPTS"
snapshots_bucket = "AUTHORIZATION_ATTEMPT_SNAPSHOTS"
subject_prefix = "authorization-attempts"
[locations.credential_history]
events_stream = "CONFIGURED_CUSTODY_HISTORY"
snapshots_bucket = "CONFIGURED_CUSTODY_SNAPSHOTS"
[[account_identity_keys]]
tenant = "{tenant}"
project = "project"
epoch = 1
write_generation = 1
recovery_fence = 1
[[account_identity_keys.keys]]
generation = 1
material_file = "/fixture/account-identity.key"
"#,
        XKey::new().public_key(),
        broker_key.public_key(),
        XKey::new().public_key(),
        XKey::new().public_key(),
    );
    let config = read_config(document.clone()).unwrap();
    assert!(matches!(
        read_config(document.replace("service = \"identity-probe\"", "service = \"connector-control\"")),
        Err(ConnectorAuthoritiesError::InvalidIdentityProbeWorker)
    ));
    assert!(matches!(
        config.open_stage_authority(tenant.clone(), parent.clone()).await,
        Err(ConnectorAuthoritiesError::MissingStageAuthorities)
    ));
    let config = read_config(add_standing_histories(&history, document).await).unwrap();
    let unknown = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    assert!(matches!(
        config.open_stage_authority(unknown, parent.clone()).await,
        Err(ConnectorAuthoritiesError::MissingStageAuthorities)
    ));
    assert!(matches!(
        config.open_stage_authority(tenant.clone(), parent.clone()).await,
        Err(ConnectorAuthoritiesError::Events(_))
    ));
    history
        .create_stream(protected_relay_stream_config("AUTHORIZATION_ATTEMPTS", "authorization-attempts").unwrap())
        .await
        .unwrap();
    history
        .create_key_value(kv::Config {
            bucket: "AUTHORIZATION_ATTEMPT_SNAPSHOTS".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let stage = config
        .open_stage_authority(tenant.clone(), parent.clone())
        .await
        .unwrap();
    let restore_bucket = history
        .create_key_value(kv::Config {
            bucket: BROKER_RESTORE_BUCKET.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let restore_fence = BrokerRestoreFence::new(restore_bucket);
    restore_fence.advance().await.unwrap();
    let owner_files = MemFs::new();
    let owner_path = Path::new("/fixture/tenant-owners.toml");
    owner_files.insert(
        owner_path,
        format!("[tenants]\n\"{tenant}\" = [\"stage-owner\"]\n[tenant_nodes]\n\"{tenant}\" = \"tenant-1\"\n"),
    );
    let startup = super::super::NativeConnectorStartup {
        config,
        restore_fence,
        tenants: StaticTenantOwners::load(owner_path, &owner_files).unwrap(),
    };
    verify_native_exchange_route(&startup, tenant.clone(), other.clone(), parent.clone(), broker_key).await;
    verify_native_identity_route(&startup, &history, &tenant, other, &parent).await;
    let method = StageMethod::GetStagedTokenBundle;
    let subject = format!(
        "{tenant}.secrets.v1.service.connector-control.SecretExchangeService.{}",
        method.name()
    );
    let caller = StageCaller::from_subject(&subject, method).unwrap();
    let attempt = AuthorizationAttemptRef {
        resource_parent: parent.clone().into(),
        attempt_id: AuthorizationAttemptId {
            value: "unknown".into(),
        }
        .into(),
    };
    assert!(matches!(stage.admit(&caller, &attempt).await, Err(StageError::Denied)));
    Box::pin(verify_configured_custody(
        &startup, &server, &history, &tenant, &parent, &caller, &attempt,
    ))
    .await;
    Box::pin(verify_attempt_bound_stage_context(
        &startup, tenant, parent, &caller, &attempt,
    ))
    .await;
}

async fn verify_attempt_bound_stage_context(
    startup: &super::super::NativeConnectorStartup,
    tenant: TenantAccount,
    parent: ProjectResourceParent,
    caller: &crate::stage_custody::StageCaller,
    attempt: &trogonai_proto::connections::types::v1alpha1::AuthorizationAttemptRef,
) {
    let (identity, write_context) = startup
        .open_attempt_bound_stage_write_context(tenant, parent)
        .await
        .unwrap();
    assert_eq!(identity.service.as_str(), "connector-control");
    assert!(matches!(
        write_context.write_context(caller, attempt).await,
        Err(StageMaterialAdapterError::Context)
    ));
}

async fn verify_native_identity_route(
    startup: &super::super::NativeConnectorStartup,
    js: &jetstream::Context,
    tenant: &TenantAccount,
    without_worker: TenantAccount,
    parent: &ProjectResourceParent,
) {
    let worker = startup
        .oauth_callbacks()
        .unwrap()
        .probe_workers
        .probe_worker(tenant)
        .await
        .unwrap();
    assert_eq!(worker.service().as_str(), "identity-probe");
    let stage = StageStore::new(
        CredentialHistoryStore::open(
            js.clone(),
            CredentialHistoryStoreConfig {
                stream: "CONFIGURED_CUSTODY_HISTORY".into(),
                snapshot_bucket: "CONFIGURED_CUSTODY_SNAPSHOTS".into(),
                resource_parent: CredentialResourceParent {
                    scope: Some(credential_resource_parent::Scope::Project(Box::new(parent.clone()))),
                },
            },
        )
        .await
        .unwrap(),
    );
    assert!(matches!(
        startup
            .open_account_identity_authority(without_worker, parent.clone(), stage.clone())
            .await,
        Err(ConnectorAuthoritiesError::MissingAccountIdentityAuthority)
    ));
    assert!(matches!(
        startup
            .open_account_identity_authority(tenant.clone(), ProjectResourceParent::default(), stage.clone())
            .await,
        Err(ConnectorAuthoritiesError::MissingAccountIdentityAuthority)
    ));
    assert!(
        startup
            .open_account_identity_authority(tenant.clone(), parent.clone(), stage)
            .await
            .is_ok()
    );
}

async fn verify_configured_custody(
    startup: &super::super::NativeConnectorStartup,
    server: &JetStreamTestServer,
    js: &jetstream::Context,
    tenant: &TenantAccount,
    parent: &ProjectResourceParent,
    caller: &StageCaller,
    attempt: &AuthorizationAttemptRef,
) {
    #[derive(Clone)]
    struct DeniedMaterial;

    impl StageMaterial for DeniedMaterial {
        async fn promote(&self, _: StageMaterialPromotion) -> Result<PromotedStageMaterial, StageError> {
            Err(StageError::Denied)
        }

        async fn destroy(&self, _: &SecretVersionRef) -> Result<(), StageError> {
            Err(StageError::Denied)
        }
    }

    js.create_key_value(kv::Config {
        bucket: ACCOUNT_IDENTITY_REGISTRY_BUCKET.to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
    let fs = MemFs::new();
    fs.insert("/fixture/account-identity.key", URL_SAFE_NO_PAD.encode([17_u8; 32]));
    let opening = startup.open_native_custody(
        js,
        tenant.clone(),
        parent.clone(),
        DeniedMaterial,
        XkeyAccountIdentityProbeSealer::from_xkey(XKey::new()),
        &fs,
    );
    let opening = Box::pin(opening);
    let custody = opening.await.unwrap();
    let lifecycle = custody.exchange_stage().unwrap();
    assert!(matches!(
        lifecycle.staged_metadata(caller, attempt).await,
        Err(StageError::Denied)
    ));
    let stop = CancellationToken::new();
    let (ready, started) = oneshot::channel();
    let serving = tokio::spawn(custody.serve_with_ready(
        server.client().await,
        AdmissionLimit::default(),
        stop.clone(),
        move || {
            let _ = ready.send(());
        },
    ));
    tokio::time::timeout(Duration::from_secs(5), started)
        .await
        .unwrap()
        .unwrap();
    assert!(js.get_stream(CREDENTIAL_HISTORY_STREAM).await.is_err());
    stop.cancel();
    tokio::time::timeout(Duration::from_secs(5), serving)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

async fn verify_native_exchange_route(
    startup: &super::super::NativeConnectorStartup,
    tenant: TenantAccount,
    other: TenantAccount,
    parent: ProjectResourceParent,
    broker_key: XKey,
) {
    struct UnusedStage;

    impl AuthorizationCodeStage for UnusedStage {
        type Error = StageFailure;

        async fn stage(&self, _request: StageAuthorizationCodeRequest) -> Result<StagedAuthorizationCode, Self::Error> {
            Err(StageFailure::Unavailable)
        }

        async fn staged(
            &self,
            _attempt: &AuthorizationAttemptRef,
        ) -> Result<Option<StagedAuthorizationCode>, Self::Error> {
            Err(StageFailure::Unavailable)
        }

        fn classify(&self, error: &Self::Error) -> StageFailure {
            *error
        }
    }

    let service_seed = SecretString::new(XKey::new().seed().unwrap()).unwrap();
    let service = XkeySealer::from_seed(&service_seed).unwrap();
    let seed_file = Path::new("/fixture/service.seed");
    let fs = MemFs::new();
    fs.insert(seed_file, service_seed.as_str());
    fs.insert("/fixture/broker.seed", broker_key.seed().unwrap());
    fs.insert("/fixture/state.key", URL_SAFE_NO_PAD.encode([0_u8; 32]));
    let route = NativeConnectorExchangeRoute {
        tenant: tenant.clone(),
        parent,
        provider_app: ProviderAppRef {
            resource_parent: ProviderAppParent {
                scope: Some(provider_app_parent::Scope::Platform(Box::default())),
            }
            .into(),
            provider_app_id: ProviderAppId {
                value: "provider-app".into(),
            }
            .into(),
        },
    };
    let exchange = startup
        .open_code_exchange(
            route,
            &SecretReference::File(seed_file.to_path_buf()),
            &service,
            &InMemoryEnv::new(),
            &fs,
            NativeConnectorExchangeInputs {
                client_authentication: UnavailableClientAuthentication,
                authentication_context: UnavailableCodeExchangeAuthenticationContext,
                effects: ProviderGrantEffects::new(ReqwestProviderHttp::new().unwrap(), SystemTime::now),
                stage: UnusedStage,
            },
        )
        .await
        .unwrap();
    assert_eq!(exchange.exchange.capsule_reply_key.as_str(), broker_key.public_key());
    let register = |account: &TenantAccount| {
        CapsuleCaller::from_open_subject(&format!(
            "{account}.secrets.v1.service.connector-control.SecretExchangeService.OpenTransactionCapsule"
        ))
        .unwrap()
    };
    let matches = CapsuleScope::new(tenant.clone(), "project", "attempt").unwrap();
    assert!(
        exchange
            .capsule_admission
            .admit_open(&register(&tenant), &matches)
            .await
            .is_ok()
    );
    let foreign = CapsuleScope::new(other.clone(), "project", "attempt").unwrap();
    assert!(
        exchange
            .capsule_admission
            .admit_open(&register(&other), &foreign)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn opens_only_existing_protected_authorization_attempt_history_for_the_requested_project() {
    let server = JetStreamTestServer::start().await;
    let history = server.jetstream().await;
    let document = config_file(server.address(), "nats://restore.example:4222");
    let parent = ProjectResourceParent {
        project_id: ProjectId {
            value: "project".into(),
        }
        .into(),
    };
    let config = read_config(document.clone()).unwrap();
    assert!(matches!(
        config.open_authorization_attempts(&parent).await,
        Err(ConnectorAuthoritiesError::MissingAuthorizationAttempts)
    ));

    let config = read_config(format!(
        r#"{document}
[locations.authorization_attempts]
events_stream = "AUTHORIZATION_ATTEMPTS"
snapshots_bucket = "AUTHORIZATION_ATTEMPT_SNAPSHOTS"
subject_prefix = "authorization-attempts"
"#
    ))
    .unwrap();
    let restore_bucket = history
        .create_key_value(kv::Config {
            bucket: BROKER_RESTORE_BUCKET.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let startup = super::super::NativeConnectorStartup {
        config,
        restore_fence: BrokerRestoreFence::new(restore_bucket),
        tenants: StaticTenantOwners::new(),
    };
    assert!(matches!(
        startup.open_authorization_attempts(&parent).await,
        Err(ConnectorAuthoritiesError::Events(_))
    ));
    assert!(history.get_stream("AUTHORIZATION_ATTEMPTS").await.is_err());
    assert!(history.get_key_value("AUTHORIZATION_ATTEMPT_SNAPSHOTS").await.is_err());

    history
        .create_stream(stream::Config {
            name: "AUTHORIZATION_ATTEMPTS".into(),
            subjects: vec!["authorization-attempts.>".into()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(matches!(
        startup.open_authorization_attempts(&parent).await,
        Err(ConnectorAuthoritiesError::Snapshots(_))
    ));
    history
        .create_key_value(kv::Config {
            bucket: "AUTHORIZATION_ATTEMPT_SNAPSHOTS".into(),
            ..Default::default()
        })
        .await
        .unwrap();

    let reader = startup.open_authorization_attempts(&parent).await.unwrap();
    let (state, position) = reader.read_attempt(&parent, "unknown").await.unwrap();
    assert!(state.present().is_none());
    assert_eq!(position, None);
    let other = ProjectResourceParent {
        project_id: ProjectId {
            value: "other-project".into(),
        }
        .into(),
    };
    assert!(reader.read_attempt(&other, "unknown").await.is_err());
}

#[test]
fn authorization_attempts_cannot_reuse_connection_projection_storage() {
    let document = config_file("nats://history.example:4222", "nats://restore.example:4222");
    let config = format!(
        r#"{document}
[locations.connections]
events_stream = "CONNECTIONS"
snapshots_bucket = "CONNECTION_SNAPSHOTS"
projections_bucket = "CONNECTION_PROJECTIONS"
catalog_prefix = "catalog"
app_prefix = "apps"
connection_prefix = "connections"
[locations.authorization_attempts]
events_stream = "AUTHORIZATION_ATTEMPTS"
snapshots_bucket = "CONNECTION_PROJECTIONS"
subject_prefix = "authorization-attempts"
"#
    );
    assert!(matches!(
        read_config(config),
        Err(ConnectorAuthoritiesError::SharedAuthorizationAttempts)
    ));
}

#[test]
fn an_empty_authority_endpoint_cannot_fall_back_to_default_nats() {
    let result = read_config(config_file("", "nats://restore.example:4222"));
    assert!(matches!(result, Err(ConnectorAuthoritiesError::MissingNatsServer)));
}

#[test]
fn ready_session_history_requires_explicit_scoped_reader_configuration() {
    let base = config_file("nats://history.example:4222", "nats://restore.example:4222");
    assert!(matches!(
        read_config(base.clone()).unwrap().ready_session_history(),
        Err(ConnectorAuthoritiesError::MissingReadySessionHistory)
    ));
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let document = format!(
        r#"{base}
[ready_session_history]
tenant = "{tenant}"
namespace = "sessions-native"
reader_service = "broker-reader"
events_stream = "READY_SESSION_HISTORY"
snapshots_bucket = "READY_SESSION_SNAPSHOTS"
minimum_replicas = 1
[ready_session_history.nats]
url = "nats://sessions.example:4222"
"#
    );
    let parsed = read_config(document.clone()).unwrap();
    let history = parsed.ready_session_history().unwrap();
    assert_eq!(history.tenant, tenant);
    assert_eq!(history.namespace.as_str(), "sessions-native");
    assert_eq!(
        history.reader,
        trogon_identity_types::SubjectPrincipal::from_tokens("service", "broker-reader").unwrap()
    );
    assert!(matches!(
        read_config(document.replace("sessions-native", "*")),
        Err(ConnectorAuthoritiesError::InvalidReadySessionHistory)
    ));
}

#[tokio::test]
async fn ready_session_artifacts_attach_to_an_existing_protected_stream() {
    let server = JetStreamTestServer::start().await;
    let base = config_file("nats://history.example:4222", "nats://restore.example:4222");
    let tenant = KeyPair::new_account().public_key();
    let address = server.address();
    let document = format!(
        r#"{base}
[ready_session_history]
tenant = "{tenant}"
namespace = "sessions-native"
reader_service = "broker-reader"
events_stream = "READY_SESSION_HISTORY"
snapshots_bucket = "READY_SESSION_SNAPSHOTS"
minimum_replicas = 1
[ready_session_history.nats]
url = "nats://unused-session-runtime.example:4222"
"#
    );
    let without_artifacts = read_config(document.clone()).unwrap();
    assert!(matches!(
        without_artifacts
            .ready_session_history()
            .unwrap()
            .open_artifacts()
            .await,
        Err(ConnectorAuthoritiesError::MissingAgentConfigurationArtifacts)
    ));
    let configured = read_config(format!(
        r#"{document}
[ready_session_history.agent_configuration_artifacts]
events_stream = "AGENT_CONFIG_ARTIFACTS"
subject_prefix = "agents.configuration"
minimum_replicas = 1
[ready_session_history.agent_configuration_artifacts.nats]
url = "{address}"
[ready_session_history.agent_revision_history]
events_stream = "AGENT_REVISION_HISTORY"
subject_prefix = "agents.revision"
minimum_replicas = 1
[ready_session_history.agent_revision_history.nats]
url = "{address}"
"#
    ))
    .unwrap();
    let history = configured.ready_session_history().unwrap();
    assert!(matches!(
        history.open_artifacts().await,
        Err(ConnectorAuthoritiesError::AgentConfigurationArtifacts(
            AgentConfigurationArtifactStoreError::MissingStorage
        ))
    ));
    let nats = server.jetstream().await;
    let config =
        AgentConfigurationArtifactStoreConfig::new("AGENT_CONFIG_ARTIFACTS", "agents.configuration", 1).unwrap();
    assert!(nats.get_stream(config.stream_name()).await.is_err());
    provision_agent_configuration_artifact_stream(&nats, &config)
        .await
        .unwrap();
    let writer = AgentConfigurationArtifactWriter::open(nats.clone(), config)
        .await
        .unwrap();
    let bytes = vec![0x18, 0x81, 0x00];
    let artifact = agent::StoredAgentConfiguration {
        configuration_digest: agent::Digest {
            algorithm: "sha256".into(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into(),
        configuration_bytes: bytes,
    };
    writer.store_once(&artifact).await.unwrap();
    let reader = history.open_artifacts().await.unwrap();
    let reference = agent::AgentConfigurationRef {
        configuration_digest: artifact.configuration_digest.clone(),
    };
    assert_eq!(reader.lookup(&reference).await.unwrap(), artifact);
    verify_broker_agent_revision_reader(history, &nats, reference, &artifact.configuration_bytes).await;
}

async fn verify_broker_agent_revision_reader(
    history: &ReadySessionHistory,
    js: &jetstream::Context,
    configuration: trogon_session_plan::wire::agent::AgentConfigurationRef,
    expected: &[u8],
) {
    assert!(matches!(
        history.open_agent_revisions().await,
        Err(ConnectorAuthoritiesError::AgentRevisionReader(
            AgentRevisionReadError::History(AgentRevisionHistoryError::MissingStorage)
        ))
    ));
    let config = AgentRevisionHistoryConfig::new("AGENT_REVISION_HISTORY", "agents.revision", 1).unwrap();
    assert!(js.get_stream(config.stream_name()).await.is_err());
    provision_agent_revision_history_stream(js, &config).await.unwrap();
    let agent_id = AgentRevisionStreamId::new("fixture-agent").unwrap();
    let event = AgentRegistryEvent(agent::AgentEvent {
        event: Some(agent::__buffa::oneof::agent_event::Event::AgentProvisioned(Box::new(
            agent::AgentProvisioned {
                agent_id: agent_id.as_str().into(),
                display_name: "Fixture Agent".into(),
                parent: "fixture-project".into(),
                revision: 1,
                configuration_ref: configuration.clone().into(),
                public_identity_key: agent::Ed25519PublicJwk {
                    x: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
                }
                .into(),
                ..Default::default()
            },
        ))),
    });
    let envelope = Event {
        id: EventId::new(uuid::Uuid::now_v7()),
        r#type: event.event_type().unwrap().to_owned(),
        content: event.encode().unwrap(),
        headers: Headers::empty(),
    };
    let subject = StreamSubject::new(config.subject_for(&agent_id)).unwrap();
    append_stream(js, subject, None, &[envelope]).await.unwrap();
    let reader = history.open_agent_revisions().await.unwrap();
    let reference = agent::AgentRevisionRef {
        agent_id: agent_id.as_str().into(),
        revision_number: 1,
        configuration: configuration.into(),
    };
    let resolved = reader.read_active_configuration(&reference).await.unwrap();
    assert_eq!(resolved.configuration_bytes(), expected);
}

#[tokio::test]
async fn account_identity_keys_require_the_exact_scope_and_live_restore_fence() {
    let server = JetStreamTestServer::start().await;
    let nats = server.jetstream().await;
    let bucket = nats
        .create_key_value(kv::Config {
            bucket: BROKER_RESTORE_BUCKET.into(),
            ..Default::default()
        })
        .await
        .unwrap();
    let restore = BrokerRestoreFence::new(bucket);
    assert_eq!(restore.advance().await.unwrap(), 1);
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let base = config_file("nats://history.example:4222", server.address());
    let document = format!(
        r#"{base}
[[account_identity_keys]]
tenant = "{tenant}"
project = "custody-project"
epoch = 3
write_generation = 2
recovery_fence = 1
[[account_identity_keys.keys]]
generation = 2
material_file = "/test/account-identity.key"
"#
    );
    let startup = super::super::NativeConnectorStartup {
        config: read_config(document).unwrap(),
        restore_fence: restore.clone(),
        tenants: StaticTenantOwners::new(),
    };
    let scope = RegistryScope::new(tenant.clone(), "custody-project").unwrap();
    let foreign = RegistryScope::new(tenant, "different-project").unwrap();
    let fs = MemFs::new();
    assert!(matches!(
        startup.open_account_identity_keys(foreign.clone(), &fs).await,
        Err(ConnectorAuthoritiesError::MissingAccountIdentityKeys)
    ));
    assert!(matches!(
        startup.open_account_identity_keys(scope.clone(), &fs).await,
        Err(ConnectorAuthoritiesError::ReadAccountIdentityKey(_))
    ));
    fs.insert("/test/account-identity.key", URL_SAFE_NO_PAD.encode([19_u8; 31]));
    assert!(matches!(
        startup.open_account_identity_keys(scope.clone(), &fs).await,
        Err(ConnectorAuthoritiesError::InvalidAccountIdentityKeys)
    ));
    fs.insert("/test/account-identity.key", URL_SAFE_NO_PAD.encode([19_u8; 32]));
    let keys = startup.open_account_identity_keys(scope.clone(), &fs).await.unwrap();
    let admitted = keys.admitted(&scope).await.unwrap();
    assert_eq!(
        (admitted.epoch, admitted.write_generation, admitted.recovery_fence),
        (3, 2, 1)
    );
    let input = FingerprintInput::new(
        2,
        FingerprintBoundary {
            tenant: scope.tenant().clone(),
            custody_project_id: scope.project().into(),
            owner: IdentityOwner::Project(scope.project().into()),
            connector_id: "connector".into(),
            exact_issuer: "https://issuer.example".into(),
            app: IdentityAppBoundary::Platform {
                provider_app_id: "app".into(),
            },
            canonical_resource: None,
            subject_kind: ProviderSubjectKind::User,
        },
        ProviderIdentityTuple::new("fixture-account", None, None, None, None).unwrap(),
    )
    .unwrap();
    let expected = AccountIdentityKey::from_bytes([19_u8; 32]).hmac(&input.frame().unwrap());
    assert_eq!(keys.alias(&scope, 2, &input).await.unwrap(), expected);
    assert_eq!(keys.admitted(&foreign).await, Err(KeyError::Unavailable));
    assert_eq!(restore.advance().await.unwrap(), 2);
    assert_eq!(keys.admitted(&scope).await, Err(KeyError::Unavailable));
    assert_eq!(keys.alias(&scope, 2, &input).await, Err(KeyError::Unavailable));
    assert!(matches!(
        startup.open_account_identity_keys(scope, &fs).await,
        Err(ConnectorAuthoritiesError::StaleAccountIdentityKeys)
    ));
}

#[test]
fn oauth_token_material_has_explicit_child_scopes() {
    let document = config_file("nats://history.example:4222", "nats://restore.example:4222");
    assert!(read_config(document.clone()).unwrap().token_set_material().is_none());
    let configured = format!(
        r#"{document}
[token_set_material.read]
role = "token-set-reader"
policy = "token-set-read"
[token_set_material.write]
role = "token-set-writer"
policy = "token-set-runtime"
"#
    );
    let config = read_config(configured.clone()).unwrap();
    let scopes = config.token_set_material().unwrap();
    assert_eq!(scopes.read.role().as_str(), "token-set-reader");
    assert_eq!(scopes.write.policy().as_str(), "token-set-runtime");
    assert!(scopes.create.is_none());
    assert!(scopes.destroy.is_none());
    let with_create = format!(
        r#"{configured}
[token_set_material.create]
role = "token-set-creator"
policy = "token-set-create"
[token_set_material.destroy]
role = "token-set-stage-destroyer"
policy = "token-set-stage-destroy"
"#
    );
    let config = read_config(with_create.clone()).unwrap();
    let creator = config.token_set_material().unwrap().create.as_ref().unwrap();
    assert_eq!(creator.role().as_str(), "token-set-creator");
    assert_eq!(creator.policy().as_str(), "token-set-create");
    assert_eq!(
        config
            .token_set_material()
            .unwrap()
            .destroy
            .as_ref()
            .unwrap()
            .role()
            .as_str(),
        "token-set-stage-destroyer"
    );
    assert!(matches!(
        read_config(with_create.replace("token-set-creator", "token/create/*")),
        Err(ConnectorAuthoritiesError::TokenSetChildScope(_))
    ));
}

#[tokio::test]
async fn staged_owner_assignment_requires_exact_tenant_project_and_service() {
    let history = config_file("nats://history.example:4222", "nats://restore.example:4222");
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let foreign = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let owner = CredentialOwnerId::new("stage-owner").unwrap();
    let parent = ProjectResourceParent {
        project_id: ProjectId {
            value: "custody-project".into(),
        }
        .into(),
    };
    let other_project = ProjectResourceParent {
        project_id: ProjectId {
            value: "other-project".into(),
        }
        .into(),
    };
    let document = format!(
        r#"{history}
[oauth_callbacks]
environment = "development"
[[oauth_callbacks.apps]]
scope = "platform"
app_id = "provider-app"
callback_uri = "https://console.example.invalid/oauth/callback"
[[oauth_callbacks.services]]
tenant = "{tenant}"
connections_service = "connector-control"
callback_sender_xkey = "{}"
broker_service = "broker"
broker_recipient_xkey = "{}"
[token_set_material.read]
role = "stage-reader"
policy = "stage-read"
[token_set_material.write]
role = "stage-writer"
policy = "stage-write"
[[token_set_material.staged_owners]]
tenant = "{tenant}"
project = "custody-project"
owner = "{owner}"
"#,
        XKey::new().public_key(),
        XKey::new().public_key(),
    );
    let config = read_config(document.clone()).unwrap();
    let held_by_another = StaticTenantOwners::new().with_owner(foreign, owner.clone());
    assert!(matches!(
        config
            .staged_assignment(tenant.clone(), parent.clone(), &held_by_another)
            .await,
        Err(ConnectorAuthoritiesError::MissingStageStoreOwner)
    ));
    let held = StaticTenantOwners::new().with_owner(tenant.clone(), owner.clone());
    assert!(matches!(
        config
            .staged_assignment(tenant.clone(), other_project.clone(), &held)
            .await,
        Err(ConnectorAuthoritiesError::MissingStageStoreOwner)
    ));
    let (identity, source) = config
        .staged_assignment(tenant.clone(), parent.clone(), &held)
        .await
        .unwrap();
    assert_eq!(identity.tenant, tenant);
    assert_eq!(identity.service.as_str(), "connector-control");
    let method = StageMethod::GetStagedTokenBundle;
    let caller = |service: &str| {
        StageCaller::from_subject(
            &format!(
                "{tenant}.secrets.v1.service.{service}.SecretExchangeService.{}",
                method.name()
            ),
            method,
        )
        .unwrap()
    };
    let mut request = AuthorizationAttemptRef {
        resource_parent: parent.into(),
        attempt_id: AuthorizationAttemptId {
            value: "attempt".into(),
        }
        .into(),
    };
    assert!(source.assignment(&caller("broker"), &request).await.is_err());
    let assignment = source.assignment(&caller("connector-control"), &request).await.unwrap();
    assert_eq!(assignment.owner_id, owner);
    assert_eq!(assignment.attempt_ref, request);
    request.resource_parent = other_project.into();
    assert!(source.assignment(&caller("connector-control"), &request).await.is_err());

    let reused_owner = format!(
        r#"{document}
[[token_set_material.staged_owners]]
tenant = "{tenant}"
project = "other-project"
owner = "{owner}"
"#
    );
    assert!(matches!(
        read_config(reused_owner),
        Err(ConnectorAuthoritiesError::InvalidStageStoreOwner)
    ));
}

#[test]
fn key_custody_startup_uses_only_the_configured_reader() {
    let (_, module) = module_path!().split_once("::").unwrap();
    let child = format!("{module}::key_custody_startup_fixture");
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &child, "--ignored"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "configured Key Custody startup failed: {}",
        result.status
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
}

#[tokio::test]
#[ignore = "run in a subprocess by key_custody_startup_uses_only_the_configured_reader"]
async fn key_custody_startup_fixture() {
    let connector = JetStreamTestServer::start_with_atomic_batches().await;
    let key_custody = JetStreamTestServer::start_with_atomic_batches().await;
    let connector_js = connector.jetstream().await;
    let key_js = key_custody.jetstream().await;
    KeyCustodyStores::open(connector_js.clone(), KeyCustodyStoreConfig::default())
        .await
        .unwrap();
    let document = config_file(connector.address(), connector.address());
    let without_key_custody = read_config(document.clone()).unwrap();
    assert!(matches!(
        without_key_custody.open_key_custody().await,
        Err(ConnectorAuthoritiesError::MissingKeyCustodyNats)
    ));

    let configured = format!("{document}\n[key_custody_nats]\nurl = \"{}\"\n", key_custody.address());
    let config = read_config(configured.clone()).unwrap();
    assert!(matches!(
        config.open_key_custody().await,
        Err(ConnectorAuthoritiesError::KeyCustodyStores(
            KeyCustodyStoreError::ReadStreamUnavailable { .. }
        ))
    ));
    assert!(key_js.get_stream(KEY_CUSTODY_STREAM).await.is_err());
    KeyCustodyStores::open(key_js, KeyCustodyStoreConfig::default())
        .await
        .unwrap();
    let restore_bucket = connector_js
        .create_key_value(kv::Config {
            bucket: BROKER_RESTORE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut startup = super::super::NativeConnectorStartup {
        config,
        restore_fence: BrokerRestoreFence::new(restore_bucket),
        tenants: StaticTenantOwners::new(),
    };
    startup.open_key_custody().await.unwrap();
    let timeout = Duration::from_secs(1);
    let transport = OpenBaoRegistrationTransport::new(SystemDnsResolver, PublicEgress, timeout);
    assert!(matches!(
        startup
            .open_token_set_envelope(transport.clone(), StaticOpenBaoToken::new(String::new()), timeout)
            .await,
        Err(super::super::BrokerStartupError::KeyCustodyTokenScope)
    ));
    let tokens =
        OpenBaoRegistrationTokenSource::data_plane(StaticJwtCredential::new(String::new()), transport.clone(), timeout);
    startup
        .open_token_set_envelope(transport, tokens, timeout)
        .await
        .unwrap();

    let fs = Arc::new(MemFs::new());
    assert!(matches!(
        startup.open_configured_token_set_envelope(fs.clone()).await,
        Err(super::super::BrokerStartupError::MissingKeyCustodyDataPlane)
    ));
    let workload = format!(
        r#"{configured}
[key_custody_data_plane]
workload_jwt_file = "/fixture/key-custody.jwt"
timeout_ms = 1000
"#
    );
    assert!(read_config(workload.replace("timeout_ms = 1000", "timeout_ms = 0")).is_err());
    startup.config = read_config(workload).unwrap();
    assert!(matches!(
        startup.open_configured_token_set_envelope(fs.clone()).await,
        Err(super::super::BrokerStartupError::KeyCustodyWorkloadJwt(_))
    ));
    fs.insert("/fixture/key-custody.jwt", "fixture-not-a-compact-jwt");
    assert!(matches!(
        startup.open_configured_token_set_envelope(fs.clone()).await,
        Err(super::super::BrokerStartupError::KeyCustodyWorkloadJwt(_))
    ));
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256"}"#);
    let claims = URL_SAFE_NO_PAD.encode(br#"{"sub":"fixture"}"#);
    let signature = URL_SAFE_NO_PAD.encode([1_u8, 2, 3]);
    fs.insert("/fixture/key-custody.jwt", format!("{header}.{claims}.{signature}\n"));
    startup.open_configured_token_set_envelope(fs).await.unwrap();
}

#[test]
fn live_oauth_owner_lookup_requires_both_binding_histories() {
    let document = config_file("nats://history.example:4222", "nats://restore.example:4222").replace(
        "[locations]\n",
        &format!("[locations]\nlive_token_set_owners_bucket = \"{OWNERS}\"\n"),
    );
    assert!(matches!(
        read_config(document),
        Err(ConnectorAuthoritiesError::MissingOAuthBindingHistories)
    ));
}

#[tokio::test]
async fn native_live_oauth_owners_require_provisioned_history() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    assert!(matches!(
        open_live_token_set_owners(&js, Some(OWNERS)).await,
        Err(ConnectorAuthoritiesError::LiveTokenSetOwners(
            LiveTokenSetOwnerError::StoreUnavailable
        ))
    ));
    provision_live_oauth_owners(&js).await;
    assert!(open_live_token_set_owners(&js, Some(OWNERS)).await.unwrap().is_some());
}

#[tokio::test]
async fn native_egress_attachment_refuses_a_wrong_stream_scope() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let mut location = provision_session_egress(&js).await;
    assert!(open_session_egress(&js, Some(&location)).await.unwrap().is_some());
    location.subject_prefix = "unrelated.session.egress".to_owned();
    assert!(matches!(
        open_session_egress(&js, Some(&location)).await,
        Err(ConnectorAuthoritiesError::SessionEgress(
            EgressPermissionHistoryError::StreamScope
        ))
    ));
}

#[tokio::test]
async fn native_connector_authorities_open_protected_histories_and_require_the_independent_restore_fence() {
    let history = JetStreamTestServer::start_with_atomic_batches().await;
    let restore = JetStreamTestServer::start().await;
    let history_js = history.jetstream().await;
    let restore_js = restore.jetstream().await;
    let broker_restore = BrokerRestoreFence::new(
        restore_js
            .create_key_value(kv::Config {
                bucket: BROKER_RESTORE_BUCKET.to_owned(),
                ..Default::default()
            })
            .await
            .unwrap(),
    );
    let epoch = broker_restore.advance().await.unwrap();
    for (name, bucket, prefix) in [
        (GRANTS, "GRANTS_SNAPSHOTS", "connection-grants"),
        (PERMITS, "PERMITS_SNAPSHOTS", "connection-permissions"),
        (RELAY, "RELAY_SNAPSHOTS", "relay.journal"),
    ] {
        history_js
            .create_stream(protected_relay_stream_config(name, prefix).unwrap())
            .await
            .unwrap();
        history_js
            .create_key_value(kv::Config {
                bucket: bucket.to_owned(),
                ..Default::default()
            })
            .await
            .unwrap();
    }
    provision_connection_audit_stream(&history_js, NonZeroUsize::MIN)
        .await
        .unwrap();

    let document = config_file(history.address(), restore.address());
    let config = read_config(document.clone()).unwrap();
    assert!(matches!(
        config.open(broker_restore.clone(), StaticTenantOwners::new()).await,
        Err(ConnectorAuthoritiesError::Correlation(
            RelayCorrelationOpenError::Restore(_)
        ))
    ));
    assert!(restore_js.get_key_value(RESTORE_FENCE_BUCKET).await.is_err());
    let fence = restore_js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    RestoreFence::new(fence).advance().await.unwrap();
    assert!(history_js.get_key_value(RESTORE_FENCE_BUCKET).await.is_err());

    let sources = read_config(document.clone())
        .unwrap()
        .open(broker_restore.clone(), StaticTenantOwners::new())
        .await
        .unwrap();
    let grant_ref = ConnectionGrantRef {
        grant_id: Some(ConnectionGrantId {
            value: "grant-1".to_owned(),
        })
        .into(),
        resource_parent: Some(ProjectResourceParent {
            project_id: Some(ProjectId {
                value: "project-1".to_owned(),
            })
            .into(),
        })
        .into(),
    };
    assert!(matches!(
        sources.grants.grant(&grant_ref).await,
        Err(AdmissionError::Denied("grant missing"))
    ));
    assert!(matches!(
        sources
            .invocations
            .acknowledgement(InvocationQuery {
                tenant_id: NodeId {
                    value: "tenant-1".to_owned()
                },
                grant_ref,
                invocation_id: InvocationId {
                    value: "invocation-1".to_owned()
                },
                correlation_id: AuditCorrelationId {
                    value: "correlation-1".to_owned()
                },
            })
            .await,
        Err(AdmissionError::Denied("audit correlation"))
    ));

    drop(sources);

    let wrong_permit_scope = document.replace("connection-permissions", "other-permissions");
    assert!(matches!(
        read_config(wrong_permit_scope)
            .unwrap()
            .open(broker_restore.clone(), StaticTenantOwners::new())
            .await,
        Err(ConnectorAuthoritiesError::Permit(
            ConnectionPermissionReadError::EventSubjectScope(_)
        ))
    ));

    Box::pin(projects::tests::verify_personal_startup(
        &history_js,
        broker_restore.clone(),
        read_config(document.clone()).unwrap(),
    ))
    .await;
    Box::pin(verify_configured_runtime(history_js, broker_restore, epoch, document)).await;
}

async fn verify_configured_runtime(
    history_js: Context,
    broker_restore: BrokerRestoreFence,
    epoch: u64,
    document: String,
) {
    let document = format!(
        "{document}\n[locations.executor_registrations]\nevents_stream = \"EXECUTORS\"\nsnapshots_bucket = \"EXECUTORS_SNAPSHOTS\"\n"
    );
    assert!(matches!(
        read_config(document.clone())
            .unwrap()
            .open(broker_restore.clone(), StaticTenantOwners::new())
            .await,
        Err(ConnectorAuthoritiesError::Executor(
            ExecutorRegistrationStoreError::Stream(_)
        ))
    ));
    history_js
        .create_stream(executor_registration_stream_config("EXECUTORS"))
        .await
        .unwrap();
    history_js
        .create_key_value(kv::Config {
            bucket: "EXECUTORS_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let account = KeyPair::new_account().public_key();
    let caller = ReleaseCaller::from_route_tokens(&account, "service", "relay").unwrap();
    let fs = MemFs::new();
    let path = Path::new("/etc/trogon/tenant-owners.toml");
    fs.insert(
        path,
        format!("[tenants]\n\"{account}\" = [\"project-1\"]\n[tenant_nodes]\n\"{account}\" = \"tenant-1\"\n"),
    );
    let tenants = StaticTenantOwners::load(path, &fs).unwrap();
    let writer = JetStreamExecutorRegistrationOwner::open(
        &history_js,
        "EXECUTORS",
        "EXECUTORS_SNAPSHOTS",
        broker_restore.clone(),
    )
    .await
    .unwrap();
    let now = SystemTime::now();
    let registration = AuthoritativeExecutorRegistration {
        tenant_id: NodeId {
            value: "tenant-1".to_owned(),
        },
        tenant_account: caller.tenant().clone(),
        principal_id: PrincipalId {
            value: "relay".to_owned(),
        },
        registration_revision: 1,
        recovery_fence: epoch,
        reply_xkey: RequesterXkey::parse(&XKey::new().public_key()).unwrap(),
        project_scope: ExecutorProjectScope::Only(vec![ProjectId {
            value: "project-1".to_owned(),
        }]),
        issued_at: now,
        expires_at: now + Duration::from_secs(120),
    };
    writer.issue(0, registration.clone()).await.unwrap();
    let project = ProjectResourceParent {
        project_id: Some(ProjectId {
            value: "project-1".to_owned(),
        })
        .into(),
    };
    let parent = CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project.clone()))),
    };
    let secret_ref = SecretRef { id: "a".repeat(43) };
    let sources = read_config(document.clone())
        .unwrap()
        .open(broker_restore.clone(), tenants.clone())
        .await
        .unwrap();
    assert!(matches!(
        sources.credentials.load(&parent, &secret_ref).await,
        Err(AdmissionError::Unavailable)
    ));

    let with_credentials = format!(
        "{document}\n[locations.credential_history]\nevents_stream = \"CREDENTIALS\"\nsnapshots_bucket = \"CREDENTIALS_SNAPSHOTS\"\n"
    );
    assert!(matches!(
        read_config(with_credentials.clone())
            .unwrap()
            .open(broker_restore.clone(), tenants.clone())
            .await,
        Err(ConnectorAuthoritiesError::Events(_))
    ));
    for (name, subject) in [
        ("WRONG_CREDENTIALS", "other.credentials"),
        ("CREDENTIALS", CREDENTIAL_HISTORY_SUBJECT_PREFIX),
    ] {
        history_js
            .create_stream(protected_relay_stream_config(name, subject).unwrap())
            .await
            .unwrap();
    }
    history_js
        .create_key_value(kv::Config {
            bucket: "CREDENTIALS_SNAPSHOTS".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    let wrong_history = with_credentials.replace(
        "events_stream = \"CREDENTIALS\"",
        "events_stream = \"WRONG_CREDENTIALS\"",
    );
    assert!(matches!(
        read_config(wrong_history)
            .unwrap()
            .open(broker_restore.clone(), tenants.clone())
            .await,
        Err(ConnectorAuthoritiesError::CredentialHistoryScope)
    ));

    let mut document = Box::pin(add_standing_histories(&history_js, with_credentials))
        .await
        .replace(
            "[locations]\n",
            &format!("[locations]\nlive_token_set_owners_bucket = \"{OWNERS}\"\n"),
        );
    let egress = Box::pin(provision_session_egress(&history_js)).await;
    document.push_str(&format!(
        "\n[locations.session_egress]\nevents_stream = \"{}\"\nsnapshots_bucket = \"{}\"\nsubject_prefix = \"{}\"\n",
        egress.events_stream, egress.snapshots_bucket, egress.subject_prefix,
    ));
    Box::pin(provision_live_oauth_owners(&history_js)).await;
    let sources = read_config(document)
        .unwrap()
        .open(broker_restore, tenants)
        .await
        .unwrap();
    assert!(sources.live_token_set_owners.is_some());
    assert!(sources.custody_readers().is_ok());
    assert!(sources.credentials.load(&parent, &secret_ref).await.unwrap().is_none());
    let connection = ConnectionRef {
        resource_parent: Some(project.clone()).into(),
        connection_id: Some(ConnectionId {
            value: "missing-connection".to_owned(),
        })
        .into(),
        ..Default::default()
    };
    assert!(matches!(
        sources.connections.connection(&connection).await,
        Err(AdmissionError::Denied("connection missing"))
    ));
    assert!(matches!(
        sources
            .account_claims
            .claim(AccountClaimQuery {
                tenant_id: registration.tenant_id.clone(),
                connection_ref: connection,
                claim_id: ProviderAccountClaimId {
                    value: "missing-claim".to_owned()
                },
                provider_account: Default::default(),
            })
            .await,
        Err(AdmissionError::Denied("account claim"))
    ));
    let executors = sources.executors.clone();
    let observed = executors.registration(&caller).await.unwrap();
    assert_eq!(observed.registration_revision, 1);
    assert_eq!(observed.recovery_fence, epoch);
    assert_eq!(observed.project_scope, ["project-1"]);
    let query = CustodyExecutorQuery {
        tenant_id: registration.tenant_id.clone(),
        project: project.clone(),
        principal_id: registration.principal_id.clone(),
    };
    assert_eq!(executors.resolve(query.clone()).await.unwrap().registration, observed);
    let acquisition = AcquisitionRef {
        tenant_id: Some(registration.tenant_id.clone()).into(),
        resource_parent: Some(project).into(),
        acquisition_id: Some(AcquisitionId { sha256: vec![7; 32] }).into(),
    };
    let recipient = AcquisitionRecipient {
        principal_id: Some(registration.principal_id.clone()).into(),
        registration_revision: registration.registration_revision,
        recovery_fence: registration.recovery_fence,
        reply_key_sha256: Sha256::digest(registration.reply_xkey.as_str().as_bytes()).to_vec(),
    };
    let reply_key = executors
        .resolve_recipient(&acquisition, &recipient)
        .await
        .unwrap()
        .xkey;
    assert_eq!(reply_key, registration.reply_xkey);
    let stores = BrokerStores::open(history_js, BrokerStoreConfig::default())
        .await
        .unwrap();
    let ports = sources
        .into_configured_native_ports(
            stores.acquisition,
            UnavailableSessionContext,
            UnavailableFacts,
            UnavailableFacts,
        )
        .unwrap();
    let status = AdmissionContext::for_status(caller.clone(), acquisition.clone());
    ports.admission.authorize_status(&status).await.unwrap();
    writer.withdraw(1, registration).await.unwrap();
    assert!(matches!(
        executors.registration(&caller).await,
        Err(AdmissionError::Denied("executor registration"))
    ));
    assert!(matches!(
        executors.resolve(query).await,
        Err(AdmissionError::Denied("executor registration"))
    ));
    assert!(matches!(
        executors.resolve_recipient(&acquisition, &recipient).await,
        Err(RecipientError::NotFound)
    ));
    assert!(ports.admission.authorize_status(&status).await.is_err());
}

async fn provision_live_oauth_owners(js: &Context) {
    js.create_key_value(kv::Config {
        bucket: OWNERS.to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
}

async fn provision_session_egress(js: &Context) -> HistoryLocation {
    let location = HistoryLocation {
        events_stream: EGRESS.to_owned(),
        snapshots_bucket: "SESSION_EGRESS_SNAPSHOTS".to_owned(),
        subject_prefix: "session.egress".to_owned(),
    };
    js.create_stream(protected_relay_stream_config(&location.events_stream, &location.subject_prefix).unwrap())
        .await
        .unwrap();
    js.create_key_value(kv::Config {
        bucket: location.snapshots_bucket.clone(),
        ..Default::default()
    })
    .await
    .unwrap();
    location
}

async fn add_standing_histories(js: &Context, mut document: String) -> String {
    let mut resources = protected_relay_stream_config("NATIVE_CONNECTOR_RESOURCES", "native.catalog").unwrap();
    resources.subjects = ["native.catalog.>", "native.apps.>", "native.connections.>"]
        .map(str::to_owned)
        .to_vec();
    js.create_stream(resources).await.unwrap();
    js.create_stream(protected_relay_stream_config("NATIVE_CLAIMS", "native.account-claims").unwrap())
        .await
        .unwrap();
    for name in [
        "NATIVE_RESOURCES_SNAPSHOTS",
        "NATIVE_RESOURCES_PROJECTIONS",
        "NATIVE_CLAIMS_SNAPSHOTS",
    ] {
        js.create_key_value(kv::Config {
            bucket: name.to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    }
    document.push_str(
        r#"
[locations.connections]
events_stream = "NATIVE_CONNECTOR_RESOURCES"
snapshots_bucket = "NATIVE_RESOURCES_SNAPSHOTS"
projections_bucket = "NATIVE_RESOURCES_PROJECTIONS"
catalog_prefix = "native.catalog"
app_prefix = "native.apps"
connection_prefix = "native.connections"

[locations.provider_account_claims]
events_stream = "NATIVE_CLAIMS"
snapshots_bucket = "NATIVE_CLAIMS_SNAPSHOTS"
subject_prefix = "native.account-claims"
"#,
    );
    document
}
