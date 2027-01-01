#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use async_nats::jetstream::{self, kv};
use buffa::{Message as _, MessageField};
use grpc_nats_micro::ContentType;
use grpc_nats_micro::status_codec::decode_reply;
use nkeys::{KeyPair, XKey};
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::SystemClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ProjectResourceParent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_exchange_proto::v1alpha1::{
    AccountIdentityFailureReason, AttemptRef, GetAccountIdentityReceiptRequest, GetAccountIdentityReceiptResponse,
    GetStagedTokenBundleRequest, GetStagedTokenBundleResponse, ResolveFailureCategory,
    get_account_identity_receipt_response, get_staged_token_bundle_response,
};

use super::*;
use crate::account_identity::{
    ACCOUNT_IDENTITY_REGISTRY_BUCKET, AccountIdentityAuthority, AccountIdentityAuthorityOwner, AccountIdentityCaller,
    AccountIdentityMethod, AccountIdentityServerError, AuthorityError, AuthorizedAttempt, AuthorizedProbeWorker,
    JetStreamAccountIdentityStoreError, UnavailableAccountIdentityAuthority, UnavailableAccountIdentityKeys,
    XkeyAccountIdentityProbeSealer,
};
use crate::broker_credential_history::{CREDENTIAL_HISTORY_STREAM, CredentialHistoryStoreConfig};
use crate::capsule::{CapsuleServiceRegistration, StaticCapsuleRegistry, UnavailableCapsuleRegistry};
use crate::stage_custody::{
    AttemptStageFacts, CommittedActivation, PromotedStageMaterial, StageAuthority, StageCaller, StageError,
    StageMaterial, StageMaterialPromotion, StageMethod, StageServerError, staged_secret_ref_for_attempt,
};
use crate::{AdmissionLimit, RequesterXkey, TenantAccount};

const PROJECT: &str = "project-1";
const ATTEMPT: &str = "attempt-1";

#[derive(Clone)]
struct FakeStageAuthority {
    calls: Arc<AtomicUsize>,
}

impl StageAuthority for FakeStageAuthority {
    async fn admit(
        &self,
        _caller: &StageCaller,
        _attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<AttemptStageFacts, StageError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(StageError::Denied)
    }

    async fn activation(
        &self,
        _protection: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::StagePromotionProtection,
    ) -> Result<Option<CommittedActivation>, StageError> {
        Ok(None)
    }
}

#[derive(Clone)]
struct FakeStageMaterial;

impl StageMaterial for FakeStageMaterial {
    async fn promote(&self, _request: StageMaterialPromotion) -> Result<PromotedStageMaterial, StageError> {
        Err(StageError::Denied)
    }

    async fn destroy(&self, _staged_bundle_ref: &SecretVersionRef) -> Result<(), StageError> {
        Err(StageError::Denied)
    }
}

#[derive(Clone)]
struct FakeIdentityAuthority {
    connection_calls: Arc<AtomicUsize>,
    probe_calls: Arc<AtomicUsize>,
}

impl AccountIdentityAuthority for FakeIdentityAuthority {
    async fn admit_connections(
        &self,
        _caller: &AccountIdentityCaller,
        _attempt: &AttemptRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        self.connection_calls.fetch_add(1, Ordering::SeqCst);
        Err(AuthorityError::Denied)
    }

    async fn admit_probe(
        &self,
        _caller: &AccountIdentityCaller,
        _attempt: &AttemptRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedProbeWorker, AuthorityError> {
        self.probe_calls.fetch_add(1, Ordering::SeqCst);
        Err(AuthorityError::Denied)
    }
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account")
}

fn project_parent() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: PROJECT.to_owned(),
        }),
    }
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: ATTEMPT.to_owned(),
        }),
        resource_parent: MessageField::some(project_parent()),
    }
}

fn correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: "correlation-1".to_owned(),
    }
}

fn service_id(value: &str) -> RuntimeServiceId {
    RuntimeServiceId::new(value).expect("runtime service id")
}

fn registration(tenant: &TenantAccount, connections: &str, broker: &str) -> CapsuleServiceRegistration {
    let broker_key = XKey::new();
    CapsuleServiceRegistration::new(
        tenant.clone(),
        service_id(connections),
        service_id(broker),
        RequesterXkey::parse(&broker_key.public_key()).expect("broker xkey"),
    )
}

fn caller_registry(tenant: &TenantAccount) -> StaticCapsuleRegistry {
    StaticCapsuleRegistry::new([registration(tenant, "connections", "broker")]).expect("caller registry")
}

fn stage_caller(tenant: &TenantAccount, service: &str) -> StageCaller {
    StageCaller::from_subject(
        &format!(
            "{}.secrets.v1.service.{service}.SecretExchangeService.GetStagedTokenBundle",
            tenant.as_str()
        ),
        StageMethod::GetStagedTokenBundle,
    )
    .expect("stage caller")
}

fn identity_caller(tenant: &TenantAccount, service: &str, method: AccountIdentityMethod) -> AccountIdentityCaller {
    AccountIdentityCaller::from_subject(
        &format!(
            "{}.secrets.v1.service.{service}.SecretExchangeService.{}",
            tenant.as_str(),
            method.name()
        ),
        method,
    )
    .expect("identity caller")
}

fn stage_history_config() -> CredentialHistoryStoreConfig {
    let parent = project_parent();
    let credential_parent = trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CredentialResourceParent {
        scope: Some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::credential_resource_parent::Scope::Project(Box::new(parent)),
        ),
    };
    CredentialHistoryStoreConfig::new(credential_parent)
}

async fn create_identity_bucket(server: &JetStreamTestServer) {
    server
        .jetstream()
        .await
        .create_key_value(kv::Config {
            bucket: ACCOUNT_IDENTITY_REGISTRY_BUCKET.to_owned(),
            history: 1,
            storage: jetstream::stream::StorageType::File,
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .expect("create identity registry bucket");
}

fn ports<A, M, I, K, X, C, R>(
    stage_authority: A,
    stage_material: M,
    account_identity_authority: I,
    account_identity_keys: K,
    account_identity_probe_sealer: X,
    account_identity_clock: C,
    caller_policy: R,
) -> NativeCustodyPorts<A, M, I, K, X, C, R> {
    NativeCustodyPorts {
        stage_authority,
        stage_material,
        account_identity_authority,
        account_identity_keys,
        account_identity_probe_sealer,
        account_identity_clock,
        caller_policy,
    }
}

fn stage_request() -> GetStagedTokenBundleRequest {
    GetStagedTokenBundleRequest {
        attempt_ref: MessageField::some(attempt_ref()),
        staged_bundle_ref: MessageField::none(),
    }
}

fn identity_request() -> GetAccountIdentityReceiptRequest {
    let attempt = attempt_ref();
    let staged = attempt
        .attempt_id
        .as_option()
        .map(staged_secret_ref_for_attempt)
        .expect("attempt id");
    GetAccountIdentityReceiptRequest {
        attempt_ref: MessageField::some(AttemptRef {
            attempt: MessageField::some(attempt),
            staged_bundle_ref: MessageField::some(SecretVersionRef {
                secret: MessageField::some(staged),
                version: 1,
            }),
        }),
        correlation_id: MessageField::some(correlation()),
    }
}

async fn stage_response(
    client: &async_nats::Client,
    tenant: &TenantAccount,
    service: &str,
) -> GetStagedTokenBundleResponse {
    let reply = client
        .request(
            format!(
                "{}.secrets.v1.service.{service}.SecretExchangeService.GetStagedTokenBundle",
                tenant.as_str()
            ),
            stage_request().encode_to_vec().into(),
        )
        .await
        .expect("stage reply");
    decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("stage response")
}

async fn service_client(server: &JetStreamTestServer, tenant: &TenantAccount, service: &str) -> async_nats::Client {
    async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{}.service.{service}", tenant.as_str()))
        .request_timeout(Some(Duration::from_secs(1)))
        .connect(server.address())
        .await
        .expect("service client")
}

#[tokio::test]
async fn registered_caller_policy_runs_before_owner_authority() {
    let tenant = tenant();
    let registry = caller_registry(&tenant);
    let stage_calls = Arc::new(AtomicUsize::new(0));
    let identity_calls = Arc::new(AtomicUsize::new(0));
    let probe_calls = Arc::new(AtomicUsize::new(0));
    let stage = RegisteredStageAuthority::new(
        FakeStageAuthority {
            calls: Arc::clone(&stage_calls),
        },
        RegisteredCallerPolicy::new(registry.clone()),
    );
    let identity = RegisteredAccountIdentityAuthority::new(
        FakeIdentityAuthority {
            connection_calls: Arc::clone(&identity_calls),
            probe_calls: Arc::clone(&probe_calls),
        },
        RegisteredCallerPolicy::new(registry),
    );

    let unregistered = stage_caller(&tenant, "intruder");
    assert_eq!(
        stage.admit(&unregistered, &attempt_ref()).await.unwrap_err(),
        StageError::Denied
    );
    assert_eq!(stage_calls.load(Ordering::SeqCst), 0);

    let registered = stage_caller(&tenant, "connections");
    assert_eq!(
        stage.admit(&registered, &attempt_ref()).await.unwrap_err(),
        StageError::Denied
    );
    assert_eq!(stage_calls.load(Ordering::SeqCst), 1);

    let unregistered = identity_caller(&tenant, "intruder", AccountIdentityMethod::GetAccountIdentityReceipt);
    assert_eq!(
        identity
            .admit_connections(&unregistered, &AttemptRef::default(), &correlation())
            .await
            .unwrap_err(),
        AuthorityError::Denied
    );
    assert_eq!(identity_calls.load(Ordering::SeqCst), 0);

    let registered = identity_caller(&tenant, "connections", AccountIdentityMethod::GetAccountIdentityReceipt);
    assert_eq!(
        identity
            .admit_connections(&registered, &AttemptRef::default(), &correlation())
            .await
            .unwrap_err(),
        AuthorityError::Denied
    );
    assert_eq!(identity_calls.load(Ordering::SeqCst), 1);

    let probe = identity_caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );
    assert_eq!(
        identity
            .admit_probe(&probe, &AttemptRef::default(), &correlation())
            .await
            .unwrap_err(),
        AuthorityError::Denied
    );
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unavailable_owner_authorities_stay_fail_closed() {
    let tenant = tenant();
    let policy = RegisteredCallerPolicy::new(UnavailableCapsuleRegistry);
    assert_eq!(
        policy
            .admit_service(tenant.clone(), service_id("connections"))
            .await
            .unwrap_err(),
        CallerPolicyError::Unavailable
    );

    let authority = RegisteredAccountIdentityAuthority::new(
        UnavailableAccountIdentityAuthority::new(AccountIdentityAuthorityOwner::AuthorizationAttemptSource),
        RegisteredCallerPolicy::new(caller_registry(&tenant)),
    );
    let caller = identity_caller(&tenant, "connections", AccountIdentityMethod::GetAccountIdentityReceipt);
    assert_eq!(
        authority
            .admit_connections(&caller, &AttemptRef::default(), &correlation())
            .await
            .unwrap_err(),
        AuthorityError::Unavailable(AccountIdentityAuthorityOwner::AuthorizationAttemptSource)
    );

    let authority = RegisteredAccountIdentityAuthority::new(
        UnavailableAccountIdentityAuthority::new(AccountIdentityAuthorityOwner::ProbeWorkerRegistry),
        RegisteredCallerPolicy::new(caller_registry(&tenant)),
    );
    let probe = identity_caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );
    assert_eq!(
        authority
            .admit_probe(&probe, &AttemptRef::default(), &correlation())
            .await
            .unwrap_err(),
        AuthorityError::Unavailable(AccountIdentityAuthorityOwner::ProbeWorkerRegistry)
    );
}

#[tokio::test]
async fn native_custody_serves_both_protected_routes_until_shutdown() {
    let server = JetStreamTestServer::start().await;
    create_identity_bucket(&server).await;
    let tenant = tenant();
    let stage_calls = Arc::new(AtomicUsize::new(0));
    let identity_calls = Arc::new(AtomicUsize::new(0));
    let custody = NativeCustody::new(
        stage_history_config(),
        ports(
            FakeStageAuthority {
                calls: Arc::clone(&stage_calls),
            },
            FakeStageMaterial,
            FakeIdentityAuthority {
                connection_calls: Arc::clone(&identity_calls),
                probe_calls: Arc::new(AtomicUsize::new(0)),
            },
            UnavailableAccountIdentityKeys,
            XkeyAccountIdentityProbeSealer::from_xkey(XKey::new()),
            SystemClock,
            caller_registry(&tenant),
        ),
    );
    let shutdown = CancellationToken::new();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let running = tokio::spawn(custody.serve_with_ready(
        server.client().await,
        AdmissionLimit::default(),
        shutdown.clone(),
        move || {
            let _ = ready_tx.send(());
        },
    ));
    let connections = service_client(&server, &tenant, "connections").await;
    tokio::time::timeout(Duration::from_secs(10), ready_rx)
        .await
        .expect("native custody did not become ready")
        .expect("ready signal");

    let reply = connections
        .request(
            format!(
                "{}.secrets.v1.service.connections.SecretExchangeService.GetAccountIdentityReceipt",
                tenant.as_str()
            ),
            identity_request().encode_to_vec().into(),
        )
        .await
        .expect("identity reply");
    let response: GetAccountIdentityReceiptResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("identity response");
    assert!(matches!(
        response.result,
        Some(get_account_identity_receipt_response::Result::Failure(failure))
            if failure.reason.as_known() == Some(AccountIdentityFailureReason::Denied)
    ));
    assert_eq!(identity_calls.load(Ordering::SeqCst), 1);

    let response = stage_response(&connections, &tenant, "connections").await;
    assert!(matches!(
        response.result,
        Some(get_staged_token_bundle_response::Result::Failure(failure))
            if failure.category.as_known() == Some(ResolveFailureCategory::Denied)
    ));
    assert_eq!(stage_calls.load(Ordering::SeqCst), 1);

    let intruder = service_client(&server, &tenant, "intruder").await;
    let response = stage_response(&intruder, &tenant, "intruder").await;
    assert!(matches!(
        response.result,
        Some(get_staged_token_bundle_response::Result::Failure(failure))
            if failure.category.as_known() == Some(ResolveFailureCategory::Denied)
    ));
    assert_eq!(stage_calls.load(Ordering::SeqCst), 1);

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(10), running)
        .await
        .expect("native custody did not stop")
        .expect("native custody task")
        .expect("clean shutdown");
}

#[tokio::test]
async fn readiness_requires_a_server_reply_after_binding() {
    let server = JetStreamTestServer::start().await;
    create_identity_bucket(&server).await;
    let context = server.jetstream().await;
    JetStreamAccountIdentityStore::open(&context).await.unwrap();

    // Exercise the exact interval between binding and signalling. The public
    // serve future exposes no hook to remove the registry in this interval.
    context
        .delete_key_value(ACCOUNT_IDENTITY_REGISTRY_BUCKET)
        .await
        .unwrap();
    let mut announced = false;
    let result = confirm_ready(&context, || announced = true).await;
    assert!(!announced, "announced readiness without a post-bind server reply");
    assert!(matches!(result, Err(NativeCustodyError::IdentityRegistry(_))));
}

#[tokio::test]
async fn a_missing_identity_registry_prevents_any_protected_route_from_starting() {
    let server = JetStreamTestServer::start().await;
    let tenant = tenant();
    let custody = NativeCustody::new(
        stage_history_config(),
        ports(
            FakeStageAuthority {
                calls: Arc::new(AtomicUsize::new(0)),
            },
            FakeStageMaterial,
            UnavailableAccountIdentityAuthority::new(AccountIdentityAuthorityOwner::ProbeWorkerRegistry),
            UnavailableAccountIdentityKeys,
            XkeyAccountIdentityProbeSealer::from_xkey(XKey::new()),
            SystemClock,
            caller_registry(&tenant),
        ),
    );

    let ready = Arc::new(AtomicBool::new(false));
    let ready_in = Arc::clone(&ready);
    let error = tokio::time::timeout(
        Duration::from_secs(10),
        custody.serve_with_ready(
            server.client().await,
            AdmissionLimit::default(),
            CancellationToken::new(),
            move || ready_in.store(true, Ordering::SeqCst),
        ),
    )
    .await
    .expect("startup did not finish")
    .expect_err("missing registry was accepted");
    assert!(matches!(
        error,
        NativeCustodyError::IdentityRegistry(JetStreamAccountIdentityStoreError::Bucket(_))
    ));
    assert!(!ready.load(Ordering::SeqCst), "failed startup became ready");

    let connections = service_client(&server, &tenant, "connections").await;
    let response = connections
        .request(
            format!(
                "{}.secrets.v1.service.connections.SecretExchangeService.GetStagedTokenBundle",
                tenant.as_str()
            ),
            stage_request().encode_to_vec().into(),
        )
        .await;
    assert!(
        response.is_err(),
        "the stage route subscribed before the registry opened"
    );
}

#[tokio::test]
async fn cancellation_before_startup_returns_without_opening_authority_stores() {
    let server = JetStreamTestServer::start().await;
    let tenant = tenant();
    let custody = NativeCustody::new(
        stage_history_config(),
        ports(
            FakeStageAuthority {
                calls: Arc::new(AtomicUsize::new(0)),
            },
            FakeStageMaterial,
            UnavailableAccountIdentityAuthority::new(AccountIdentityAuthorityOwner::ProbeWorkerRegistry),
            UnavailableAccountIdentityKeys,
            XkeyAccountIdentityProbeSealer::from_xkey(XKey::new()),
            SystemClock,
            caller_registry(&tenant),
        ),
    );
    let shutdown = CancellationToken::new();
    shutdown.cancel();

    let ready = Arc::new(AtomicBool::new(false));
    let ready_in = Arc::clone(&ready);
    tokio::time::timeout(
        Duration::from_secs(10),
        custody.serve_with_ready(server.client().await, AdmissionLimit::default(), shutdown, move || {
            ready_in.store(true, Ordering::SeqCst)
        }),
    )
    .await
    .expect("cancelled startup did not stop")
    .expect("cancelled startup failed");
    assert!(!ready.load(Ordering::SeqCst), "cancelled startup became ready");
    assert!(
        server
            .jetstream()
            .await
            .get_stream(CREDENTIAL_HISTORY_STREAM)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn one_route_stopping_cancels_the_other() {
    let shutdown = CancellationToken::new();
    let (stage, identity) = until_either_stops(
        &shutdown,
        |_| async { Err::<(), _>(StageServerError::SubscriptionEnded) },
        |stop| async move {
            stop.cancelled().await;
            Ok::<(), AccountIdentityServerError>(())
        },
    )
    .await;

    assert!(matches!(stage, Err(StageServerError::SubscriptionEnded)));
    assert!(identity.is_ok());
}
