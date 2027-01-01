use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicUsize, Ordering},
};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::ContentType;
use grpc_nats_micro::status_codec::decode_reply;
use nkeys::{KeyPair, XKey};
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::{AuditCorrelationId as StoreAuditCorrelationId, CredentialOwnerId, CredentialVersion};
use trogon_decider_runtime::CommandId;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secret_store::{SecretMaterial, SecretStoreTokenSetGet, TokenSetLocator, TokenSetRef, TokenSetStoreError};
use trogon_std::SecretString;
use trogon_std::time::FixedEpochClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AccessExpiry, AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, CredentialResourceParent,
    Digest, GrantedAuthority, ProjectResourceParent, ProviderScope, ProviderSubjectKind, ScopeEvidence, access_expiry,
    credential_resource_parent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretVersionRef;
use trogonai_secrets_credentials_proto::v1alpha1::{CredentialPurpose, StageTokenBundle, TokenBundle};
use trogonai_secrets_exchange_proto::v1alpha1::{
    AttemptRef, RequesterXkey as ProtoRequesterXkey, ResolveFailureCategory, ResolveForTrustedUseRequest,
    ResolveForTrustedUseResponse, resolve_for_trusted_use_request, resolve_for_trusted_use_response,
};
use uuid::Uuid;

use super::*;
use crate::account_identity::{
    AccountIdentityAuthority, AccountIdentityCaller, AuthorityError, AuthorizedAttempt, AuthorizedProbeWorker,
    FingerprintBoundary, IdentityAppBoundary, IdentityComponentRequirements, IdentityOwner,
};
use crate::broker_credential_history::{CredentialHistoryStore, CredentialHistoryStoreConfig};
use crate::broker_material::{OpenedTokenSet, TokenSetOpenError, TokenSetOpener, TokenSetSealBinding};
use crate::stage_custody::{StageStore, StageTokenBundleCommand, staged_secret_ref_for_attempt};
use crate::{RequesterXkey, XkeySealer, staged_probe_access::StagedProbeAccessService};

const NOW: u64 = 1_700_000_000;
const ATTEMPT: &str = "attempt-1";
const PROJECT: &str = "project-1";
const PROBE_SERVICE: &str = "probe-worker";

fn tenant() -> crate::TenantAccount {
    static TENANT: OnceLock<crate::TenantAccount> = OnceLock::new();
    TENANT
        .get_or_init(|| crate::TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant"))
        .clone()
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: PROJECT.to_owned(),
        }),
    }
}

fn credential_parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project()))),
    }
}

fn attempt_ref(version: u64) -> AttemptRef {
    let attempt_id = AuthorizationAttemptId {
        value: ATTEMPT.to_owned(),
    };
    AttemptRef {
        attempt: MessageField::some(AuthorizationAttemptRef {
            attempt_id: MessageField::some(attempt_id.clone()),
            resource_parent: MessageField::some(project()),
        }),
        staged_bundle_ref: MessageField::some(SecretVersionRef {
            secret: MessageField::some(staged_secret_ref_for_attempt(&attempt_id)),
            version,
        }),
    }
}

fn correlation() -> AuditCorrelationId {
    AuditCorrelationId {
        value: "correlation-1".to_owned(),
    }
}

fn expiry(seconds: u64) -> AccessExpiry {
    AccessExpiry {
        evidence: Some(access_expiry::Evidence::ReportedExpiresAt(Box::new(Timestamp {
            seconds: seconds as i64,
            nanos: 0,
            ..Default::default()
        }))),
    }
}

fn token_bundle(staged_ref: &SecretVersionRef, access_expiry: AccessExpiry) -> TokenBundle {
    TokenBundle {
        secret_version_ref: MessageField::some(staged_ref.clone()),
        refresh_token_expires_at: MessageField::default(),
        granted_authority: MessageField::some(GrantedAuthority {
            scopes: vec![ProviderScope {
                value: "read".to_owned(),
            }],
            resource_refs: Vec::new(),
            evidence: ScopeEvidence::ProviderReported.into(),
        }),
        access_expiry: MessageField::some(access_expiry),
    }
}

fn worker_xkey(key: &XKey) -> RequesterXkey {
    RequesterXkey::parse(&key.public_key()).expect("worker xkey")
}

fn caller(service: &str) -> StagedProbeCaller {
    let tenant = tenant();
    let subject = format!("{tenant}.secrets.v1.service.{service}.SecretExchangeService.ResolveForTrustedUse");
    StagedProbeCaller::from_subject(&subject).expect("caller")
}

fn admitted(worker: &XKey) -> AdmittedStagedProbe {
    let attempt = attempt_ref(1);
    AdmittedStagedProbe {
        caller: caller(PROBE_SERVICE),
        tenant: tenant(),
        attempt_ref: attempt.attempt.as_option().cloned().expect("attempt"),
        staged_bundle_ref: attempt.staged_bundle_ref.as_option().cloned().expect("staged ref"),
        correlation_id: correlation(),
        attempt_expires_at: UNIX_EPOCH + Duration::from_secs(NOW + 120),
        stage_written_at: UNIX_EPOCH + Duration::from_secs(NOW - 5),
        worker_xkey: worker_xkey(worker),
    }
}

fn request(worker: &XKey) -> ResolveForTrustedUseRequest {
    ResolveForTrustedUseRequest {
        min_bundle_generation: 0,
        force_refresh: false,
        correlation_id: MessageField::some(correlation()),
        requester_xkey: MessageField::some(ProtoRequesterXkey {
            public_key: worker.public_key(),
        }),
        authorization: Some(resolve_for_trusted_use_request::Authorization::AttemptRef(Box::new(
            attempt_ref(1),
        ))),
        delivery_profile: None,
        execution_ref: MessageField::default(),
        resolve_request_id: None,
    }
}

#[derive(Clone)]
struct FakeAuthority {
    service: String,
    admitted: Arc<Mutex<Option<AdmittedStagedProbe>>>,
    recheck_fails: Arc<Mutex<bool>>,
}

impl FakeAuthority {
    fn new(service: &str, admitted: AdmittedStagedProbe) -> Self {
        Self {
            service: service.to_owned(),
            admitted: Arc::new(Mutex::new(Some(admitted))),
            recheck_fails: Arc::new(Mutex::new(false)),
        }
    }
}

impl StagedProbeAuthority for FakeAuthority {
    async fn admit(
        &self,
        caller: &StagedProbeCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<AdmittedStagedProbe, StagedProbeAccessError> {
        if caller.service().as_str() != self.service {
            return Err(StagedProbeAccessError::Denied);
        }
        let admitted = self
            .admitted
            .lock()
            .unwrap()
            .clone()
            .ok_or(StagedProbeAccessError::Denied)?;
        if attempt.attempt.as_option() != Some(&admitted.attempt_ref)
            || attempt.staged_bundle_ref.as_option() != Some(&admitted.staged_bundle_ref)
            || correlation_id != &admitted.correlation_id
        {
            return Err(StagedProbeAccessError::Denied);
        }
        Ok(admitted)
    }

    async fn recheck(&self, admitted: &AdmittedStagedProbe) -> Result<(), StagedProbeAccessError> {
        if *self.recheck_fails.lock().unwrap() {
            return Err(StagedProbeAccessError::Denied);
        }
        let attempt = AttemptRef {
            attempt: MessageField::some(admitted.attempt_ref.clone()),
            staged_bundle_ref: MessageField::some(admitted.staged_bundle_ref.clone()),
        };
        let current = self.admit(&admitted.caller, &attempt, &admitted.correlation_id).await?;
        if &current == admitted {
            Ok(())
        } else {
            Err(StagedProbeAccessError::Denied)
        }
    }
}

#[derive(Clone)]
struct FakeStage {
    stage: Arc<Mutex<Option<StagedProbeStage>>>,
    after_first: Arc<Mutex<Option<Option<StagedProbeStage>>>>,
    calls: Arc<AtomicUsize>,
}

impl FakeStage {
    fn new(stage: StagedProbeStage) -> Self {
        Self {
            stage: Arc::new(Mutex::new(Some(stage))),
            after_first: Arc::new(Mutex::new(None)),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl StagedProbeStageSource for FakeStage {
    async fn current(
        &self,
        _admitted: &AdmittedStagedProbe,
        _now: SystemTime,
    ) -> Result<Option<StagedProbeStage>, StagedProbeAccessError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call > 0
            && let Some(replacement) = self.after_first.lock().unwrap().clone()
        {
            return Ok(replacement);
        }
        Ok(self.stage.lock().unwrap().clone())
    }
}

#[derive(Clone)]
struct MaterialState {
    token: String,
    expiry: AccessExpiry,
    generation: u64,
    error: Option<StagedProbeAccessError>,
}

#[derive(Clone)]
struct FakeMaterial {
    state: Arc<Mutex<MaterialState>>,
    after_first: Arc<Mutex<Option<MaterialState>>>,
    calls: Arc<AtomicUsize>,
}

impl FakeMaterial {
    fn new(token: &str, expiry: AccessExpiry) -> Self {
        Self {
            state: Arc::new(Mutex::new(MaterialState {
                token: token.to_owned(),
                expiry,
                generation: STAGED_PROBE_BUNDLE_GENERATION,
                error: None,
            })),
            after_first: Arc::new(Mutex::new(None)),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl StagedProbeMaterial for FakeMaterial {
    async fn open(
        &self,
        _admitted: &AdmittedStagedProbe,
        _stage: &StagedProbeStage,
    ) -> Result<OpenedStagedProbe, StagedProbeAccessError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let state = if call > 0 {
            self.after_first
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| self.state.lock().unwrap().clone())
        } else {
            self.state.lock().unwrap().clone()
        };
        if let Some(error) = state.error {
            return Err(error);
        }
        Ok(OpenedStagedProbe {
            access_token: SecretString::new(state.token).expect("token"),
            access_expiry: state.expiry,
            bundle_generation: state.generation,
        })
    }
}

fn sealer(key: &XKey) -> XkeySealer {
    XkeySealer::from_seed(&SecretString::new(key.seed().expect("seed")).expect("seed string")).expect("sealer")
}

fn test_service(
    authority: FakeAuthority,
    stage: FakeStage,
    material: FakeMaterial,
    service_key: &XKey,
) -> StagedProbeAccessService<FakeAuthority, FakeStage, FakeMaterial, XkeySealer, FixedEpochClock> {
    StagedProbeAccessService::new(
        authority,
        stage,
        material,
        sealer(service_key),
        FixedEpochClock::from_secs(NOW),
    )
}

fn staged(expiry_at: u64, access_expiry: AccessExpiry) -> StagedProbeStage {
    let attempt = attempt_ref(1);
    let staged_bundle_ref = attempt.staged_bundle_ref.as_option().cloned().expect("staged ref");
    StagedProbeStage {
        staged_bundle_ref: staged_bundle_ref.clone(),
        bundle: token_bundle(&staged_bundle_ref, access_expiry),
        expires_at: UNIX_EPOCH + Duration::from_secs(expiry_at),
    }
}

fn stage_command() -> StageTokenBundle {
    let attempt = attempt_ref(1);
    let staged_bundle_ref = attempt.staged_bundle_ref.as_option().cloned().expect("staged ref");
    StageTokenBundle {
        secret_ref: staged_bundle_ref.secret.clone(),
        attempt_ref: attempt.attempt.clone(),
        connection_id: MessageField::some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionId {
                value: "connection-1".to_owned(),
            },
        ),
        bundle: MessageField::some(token_bundle(&staged_bundle_ref, expiry(NOW + 500))),
        expires_at: MessageField::some(Timestamp {
            seconds: (NOW + 60) as i64,
            nanos: 0,
            ..Default::default()
        }),
        resource_parent: MessageField::some(credential_parent()),
    }
}

fn failure(error: &StagedProbeAccessError) -> ResolveFailureCategory {
    error.failure().category.as_known().expect("category")
}

#[tokio::test]
async fn resolves_only_the_access_token_to_the_registered_worker_xkey() {
    let worker = XKey::new();
    let service_key = XKey::new();
    let access_expiry = expiry(NOW + 500);
    let material = FakeMaterial::new("probe-access-token", access_expiry.clone());
    let service = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        FakeStage::new(staged(NOW + 60, access_expiry)),
        material.clone(),
        &service_key,
    );

    let access = service
        .resolve(&caller(PROBE_SERVICE), request(&worker))
        .await
        .expect("resolve");

    assert_eq!(access.bundle_generation, STAGED_PROBE_BUNDLE_GENERATION);
    assert!(access.delivery_profile.is_none());
    assert_eq!(
        access.valid_until.as_option().expect("valid until"),
        &Timestamp::from(UNIX_EPOCH + Duration::from_secs(NOW + 60))
    );
    let sender = XKey::from_public_key(&service_key.public_key()).expect("sender");
    let opened = worker
        .open(&access.xkey_sealed_value, &sender)
        .expect("open sealed access");
    assert_eq!(opened, b"probe-access-token");
    assert!(XKey::new().open(&access.xkey_sealed_value, &sender).is_err());
    assert_eq!(material.calls(), 2, "authority/key recheck reopens material");
}

#[tokio::test]
async fn wrong_caller_attempt_version_and_xkey_are_denied() {
    let worker = XKey::new();
    let service_key = XKey::new();
    let material = FakeMaterial::new("token", expiry(NOW + 500));
    let service = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        material.clone(),
        &service_key,
    );

    let wrong_caller = service.resolve(&caller("other"), request(&worker)).await;
    assert_eq!(wrong_caller.unwrap_err(), StagedProbeAccessError::Denied);

    let mut wrong_attempt = request(&worker);
    let mut other_attempt = attempt_ref(1);
    other_attempt.attempt.as_option_mut().expect("attempt").attempt_id = MessageField::some(AuthorizationAttemptId {
        value: "attempt-2".to_owned(),
    });
    wrong_attempt.authorization = Some(resolve_for_trusted_use_request::Authorization::AttemptRef(Box::new(
        other_attempt,
    )));
    let wrong_attempt = service.resolve(&caller(PROBE_SERVICE), wrong_attempt).await;
    assert_eq!(wrong_attempt.unwrap_err(), StagedProbeAccessError::Denied);

    let mut wrong_version = request(&worker);
    wrong_version.authorization = Some(resolve_for_trusted_use_request::Authorization::AttemptRef(Box::new(
        attempt_ref(2),
    )));
    let wrong_version = service.resolve(&caller(PROBE_SERVICE), wrong_version).await;
    assert_eq!(wrong_version.unwrap_err(), StagedProbeAccessError::Denied);

    let other_key = XKey::new();
    let wrong_xkey = service.resolve(&caller(PROBE_SERVICE), request(&other_key)).await;
    assert_eq!(wrong_xkey.unwrap_err(), StagedProbeAccessError::Denied);
    assert_eq!(material.calls(), 0, "no material read before authorization");
}

#[tokio::test]
async fn grant_mcp_refresh_and_bound_delivery_are_denied() {
    let worker = XKey::new();
    let service_key = XKey::new();
    let service = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        FakeMaterial::new("token", expiry(NOW + 500)),
        &service_key,
    );

    let mut grant = request(&worker);
    grant.authorization = Some(resolve_for_trusted_use_request::Authorization::McpGrantRef(
        Box::default(),
    ));
    assert_eq!(
        service.resolve(&caller(PROBE_SERVICE), grant).await.unwrap_err(),
        StagedProbeAccessError::Denied
    );

    let mut refresh = request(&worker);
    refresh.force_refresh = true;
    refresh.min_bundle_generation = 1;
    assert_eq!(
        service.resolve(&caller(PROBE_SERVICE), refresh).await.unwrap_err(),
        StagedProbeAccessError::Denied
    );

    let mut bound = request(&worker);
    bound.delivery_profile =
        Some(trogonai_secrets_exchange_proto::v1alpha1::TrustedAccessDeliveryProfile::XkeyBoundMcpAccessV1.into());
    assert_eq!(
        service.resolve(&caller(PROBE_SERVICE), bound).await.unwrap_err(),
        StagedProbeAccessError::Denied
    );
}

#[tokio::test]
async fn expired_attempts_lost_stages_and_key_vetoes_fail_closed() {
    let worker = XKey::new();
    let service_key = XKey::new();

    let mut expired_admitted = admitted(&worker);
    expired_admitted.attempt_expires_at = UNIX_EPOCH + Duration::from_secs(NOW);
    let expired = test_service(
        FakeAuthority::new(PROBE_SERVICE, expired_admitted),
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        FakeMaterial::new("token", expiry(NOW + 500)),
        &service_key,
    );
    assert_eq!(
        expired
            .resolve(&caller(PROBE_SERVICE), request(&worker))
            .await
            .unwrap_err(),
        StagedProbeAccessError::Denied
    );

    let lost = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        FakeStage {
            stage: Arc::new(Mutex::new(None)),
            after_first: Arc::new(Mutex::new(None)),
            calls: Arc::new(AtomicUsize::new(0)),
        },
        FakeMaterial::new("token", expiry(NOW + 500)),
        &service_key,
    );
    assert_eq!(
        lost.resolve(&caller(PROBE_SERVICE), request(&worker))
            .await
            .unwrap_err(),
        StagedProbeAccessError::Denied
    );

    let vetoed = FakeMaterial::new("token", expiry(NOW + 500));
    *vetoed.state.lock().unwrap() = MaterialState {
        token: "token".to_owned(),
        expiry: expiry(NOW + 500),
        generation: STAGED_PROBE_BUNDLE_GENERATION,
        error: Some(StagedProbeAccessError::KeyDenied),
    };
    let vetoed = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        vetoed,
        &service_key,
    );
    let error = vetoed
        .resolve(&caller(PROBE_SERVICE), request(&worker))
        .await
        .unwrap_err();
    assert_eq!(error, StagedProbeAccessError::KeyDenied);
    assert_eq!(failure(&error), ResolveFailureCategory::KeyDenied);
}

#[tokio::test]
async fn authority_stage_and_material_are_rechecked_after_async_io() {
    let worker = XKey::new();
    let service_key = XKey::new();
    let authority = FakeAuthority::new(PROBE_SERVICE, admitted(&worker));
    *authority.recheck_fails.lock().unwrap() = true;
    let material = FakeMaterial::new("token", expiry(NOW + 500));
    let service = test_service(
        authority,
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        material.clone(),
        &service_key,
    );
    assert_eq!(
        service
            .resolve(&caller(PROBE_SERVICE), request(&worker))
            .await
            .unwrap_err(),
        StagedProbeAccessError::Denied
    );
    assert_eq!(material.calls(), 1, "no second open after a failed recheck");

    let stage = FakeStage::new(staged(NOW + 60, expiry(NOW + 500)));
    *stage.after_first.lock().unwrap() = Some(None);
    let service = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        stage,
        FakeMaterial::new("token", expiry(NOW + 500)),
        &service_key,
    );
    assert_eq!(
        service
            .resolve(&caller(PROBE_SERVICE), request(&worker))
            .await
            .unwrap_err(),
        StagedProbeAccessError::Denied
    );

    let material = FakeMaterial::new("token", expiry(NOW + 500));
    *material.after_first.lock().unwrap() = Some(MaterialState {
        token: "different-token".to_owned(),
        expiry: expiry(NOW + 500),
        generation: STAGED_PROBE_BUNDLE_GENERATION,
        error: None,
    });
    let service = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        material,
        &service_key,
    );
    assert_eq!(
        service
            .resolve(&caller(PROBE_SERVICE), request(&worker))
            .await
            .unwrap_err(),
        StagedProbeAccessError::Integrity
    );

    let oversized = "x".repeat(MAX_STAGED_ACCESS_TOKEN_BYTES + 1);
    let service = test_service(
        FakeAuthority::new(PROBE_SERVICE, admitted(&worker)),
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        FakeMaterial::new(&oversized, expiry(NOW + 500)),
        &service_key,
    );
    assert_eq!(
        service
            .resolve(&caller(PROBE_SERVICE), request(&worker))
            .await
            .unwrap_err(),
        StagedProbeAccessError::Integrity
    );
}

#[test]
fn strict_wire_rejects_unknown_fields() {
    let wire = StagedProbeWire::new().expect("wire");
    let worker = XKey::new();
    let encoded = request(&worker).encode_to_vec();
    let decoded = wire.decode_request(&encoded).expect("valid request");
    assert_eq!(decoded, request(&worker));

    let mut unknown = encoded;
    unknown.extend_from_slice(&[0x98, 0x06, 0x01]);
    assert!(wire.decode_request(&unknown).is_err());
}

#[tokio::test]
async fn staged_metadata_reads_the_exact_attempt_version_and_lost_state() {
    let nats = JetStreamTestServer::start().await;
    let history = CredentialHistoryStore::open(
        nats.jetstream().await,
        CredentialHistoryStoreConfig::new(credential_parent()),
    )
    .await
    .expect("history");
    let store = StageStore::new(history);
    store
        .stage_token_bundle(
            &StageTokenBundleCommand::new(store.resource_parent(), stage_command()).expect("valid stage"),
            CommandId::new(Uuid::new_v4()),
        )
        .await
        .expect("stage");
    let source = StageStoreStagedProbeStage::new(store);
    let worker = XKey::new();
    let admitted = admitted(&worker);

    let found = source
        .current(&admitted, UNIX_EPOCH + Duration::from_secs(NOW))
        .await
        .expect("read")
        .expect("stage present");
    assert_eq!(found.staged_bundle_ref, admitted.staged_bundle_ref);

    let mut wrong_version = admitted.clone();
    wrong_version.staged_bundle_ref.version = 2;
    assert_eq!(
        source
            .current(&wrong_version, UNIX_EPOCH + Duration::from_secs(NOW))
            .await
            .unwrap_err(),
        StagedProbeAccessError::Denied
    );

    let mut lost = admitted;
    let lost_attempt = AuthorizationAttemptId {
        value: "attempt-2".to_owned(),
    };
    lost.attempt_ref.attempt_id = MessageField::some(lost_attempt.clone());
    lost.staged_bundle_ref = SecretVersionRef {
        secret: MessageField::some(staged_secret_ref_for_attempt(&lost_attempt)),
        version: 1,
    };
    assert!(
        source
            .current(&lost, UNIX_EPOCH + Duration::from_secs(NOW))
            .await
            .expect("read")
            .is_none()
    );
}

#[tokio::test]
async fn nats_route_uses_core_scoped_replies_and_strict_authorization() {
    let nats = JetStreamTestServer::start().await;
    let history = CredentialHistoryStore::open(
        nats.jetstream().await,
        CredentialHistoryStoreConfig::new(credential_parent()),
    )
    .await
    .expect("history");
    let store = StageStore::new(history);
    store
        .stage_token_bundle(
            &StageTokenBundleCommand::new(store.resource_parent(), stage_command()).expect("valid stage"),
            CommandId::new(Uuid::new_v4()),
        )
        .await
        .expect("stage");

    let worker = XKey::new();
    let service_key = XKey::new();
    let authority = FakeAuthority::new(PROBE_SERVICE, admitted(&worker));
    let material = FakeMaterial::new("probe-access-token", expiry(NOW + 500));
    let service = test_service(
        authority,
        FakeStage::new(staged(NOW + 60, expiry(NOW + 500))),
        material.clone(),
        &service_key,
    );
    let server = StagedProbeServer::bind(nats.client().await, service, crate::AdmissionLimit::default())
        .await
        .expect("bind");
    let shutdown = CancellationToken::new();
    let running = tokio::spawn(server.run(shutdown.clone()));

    let tenant = tenant();
    let probe = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.{PROBE_SERVICE}"))
        .connect(nats.address())
        .await
        .expect("probe client");
    let subject = format!("{tenant}.secrets.v1.service.{PROBE_SERVICE}.SecretExchangeService.ResolveForTrustedUse");
    let reply = probe
        .request(subject.clone(), request(&worker).encode_to_vec().into())
        .await
        .expect("reply");
    let response: ResolveForTrustedUseResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("decode");
    let Some(resolve_for_trusted_use_response::Result::Access(access)) = response.result else {
        panic!("probe did not receive sealed access");
    };
    let sender = XKey::from_public_key(&service_key.public_key()).expect("sender");
    assert_eq!(
        worker.open(&access.xkey_sealed_value, &sender).expect("open"),
        b"probe-access-token"
    );

    let other = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.other"))
        .connect(nats.address())
        .await
        .expect("other client");
    let other_subject = format!("{tenant}.secrets.v1.service.other.SecretExchangeService.ResolveForTrustedUse");
    let reply = other
        .request(other_subject, request(&worker).encode_to_vec().into())
        .await
        .expect("other reply");
    let response: ResolveForTrustedUseResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("decode");
    assert!(matches!(
        response.result,
        Some(resolve_for_trusted_use_response::Result::Failure(_))
    ));

    let escaped = tokio::time::timeout(
        Duration::from_millis(750),
        other.request(subject, request(&worker).encode_to_vec().into()),
    )
    .await;
    assert!(escaped.is_err(), "reply escaped the caller's scoped inbox");

    *material.state.lock().unwrap() = MaterialState {
        token: "probe-access-token".to_owned(),
        expiry: expiry(NOW + 500),
        generation: STAGED_PROBE_BUNDLE_GENERATION,
        error: Some(StagedProbeAccessError::KeyDenied),
    };
    let reply = probe
        .request(
            format!("{tenant}.secrets.v1.service.{PROBE_SERVICE}.SecretExchangeService.ResolveForTrustedUse"),
            request(&worker).encode_to_vec().into(),
        )
        .await
        .expect("veto reply");
    let response: ResolveForTrustedUseResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("decode");
    let Some(resolve_for_trusted_use_response::Result::Failure(failure)) = response.result else {
        panic!("key veto did not fail");
    };
    assert_eq!(failure.category.as_known(), Some(ResolveFailureCategory::KeyDenied));

    shutdown.cancel();
    running.await.expect("server task").expect("clean shutdown");
}

#[derive(Clone)]
struct FakeContext(StagedProbeContext);

impl StagedProbeContextSource for FakeContext {
    async fn context(
        &self,
        _admitted: &AdmittedStagedProbe,
        _stage: &StagedProbeStage,
    ) -> Result<StagedProbeContext, StagedProbeAccessError> {
        Ok(self.0.clone())
    }
}

#[derive(Clone)]
struct FakeStore {
    material: Option<SecretMaterial>,
    error: Option<TokenSetStoreError>,
    seen: Arc<Mutex<Vec<TokenSetRef>>>,
}

impl SecretStoreTokenSetGet for FakeStore {
    async fn get_token_set(
        &self,
        token_set: &TokenSetRef,
        _correlation_id: &StoreAuditCorrelationId,
    ) -> Result<SecretMaterial, TokenSetStoreError> {
        self.seen.lock().unwrap().push(token_set.clone());
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        self.material.clone().ok_or(TokenSetStoreError::Missing {
            token_set: token_set.clone(),
        })
    }
}

#[derive(Clone)]
struct FakeOpener {
    opened: Option<OpenedTokenSet>,
    error: Option<TokenSetOpenError>,
    bindings: Arc<Mutex<Vec<TokenSetSealBinding>>>,
    sealed: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl TokenSetOpener for FakeOpener {
    async fn open(
        &self,
        sealed: &[u8],
        binding: &TokenSetSealBinding,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<OpenedTokenSet, TokenSetOpenError> {
        self.sealed.lock().unwrap().push(sealed.to_vec());
        self.bindings.lock().unwrap().push(binding.clone());
        if let Some(error) = self.error {
            return Err(error);
        }
        self.opened.clone().ok_or(TokenSetOpenError::Integrity)
    }
}

#[tokio::test]
async fn token_set_material_uses_the_staged_locator_and_ksm_opener() {
    let worker = XKey::new();
    let access_expiry = expiry(NOW + 500);
    let staged_bundle_ref = attempt_ref(1)
        .staged_bundle_ref
        .as_option()
        .cloned()
        .expect("staged ref");
    let stage = StagedProbeStage {
        staged_bundle_ref: staged_bundle_ref.clone(),
        bundle: token_bundle(&staged_bundle_ref, access_expiry.clone()),
        expires_at: UNIX_EPOCH + Duration::from_secs(NOW + 60),
    };
    let store_ref = TokenSetRef::new(
        TokenSetLocator::Staged {
            owner_id: CredentialOwnerId::new("owner").expect("owner"),
            attempt_id: trogon_secret_store::TokenSetId::new(ATTEMPT).expect("attempt id"),
        },
        CredentialVersion::initial(),
    );
    let context = StagedProbeContext {
        tenant_id: NodeId {
            value: "tenant-node".to_owned(),
        },
        staged_store_ref: store_ref.clone(),
        store_correlation_id: StoreAuditCorrelationId::new("store-correlation").expect("correlation"),
        fence: 1,
    };
    let store = FakeStore {
        material: Some(SecretMaterial::Plaintext(
            SecretString::new(STANDARD.encode(b"sealed-envelope")).expect("stored"),
        )),
        error: None,
        seen: Arc::new(Mutex::new(Vec::new())),
    };
    let opener = FakeOpener {
        opened: Some(OpenedTokenSet {
            access_token: SecretString::new("staged-token").expect("token"),
            refresh_token: None,
            access_expiry,
            refresh_token_expires_at: None,
            earliest_refresh_at: None,
            granted_scope: None,
            bundle_generation: STAGED_PROBE_BUNDLE_GENERATION,
            operation_id: "operation-1".to_owned(),
            fence: 1,
        }),
        error: None,
        bindings: Arc::new(Mutex::new(Vec::new())),
        sealed: Arc::new(Mutex::new(Vec::new())),
    };
    let material = TokenSetStagedProbeMaterial::new(FakeContext(context), store.clone(), opener.clone());

    let opened = material.open(&admitted(&worker), &stage).await.expect("open");

    assert_eq!(opened.access_token.as_str(), "staged-token");
    assert_eq!(opened.bundle_generation, STAGED_PROBE_BUNDLE_GENERATION);
    assert_eq!(store.seen.lock().unwrap().as_slice(), std::slice::from_ref(&store_ref));
    assert_eq!(opener.sealed.lock().unwrap().as_slice(), &[b"sealed-envelope".to_vec()]);
    let binding = opener.bindings.lock().unwrap()[0].clone();
    assert_eq!(binding.purpose, CredentialPurpose::Staged);
    assert_eq!(binding.bundle_generation, STAGED_PROBE_BUNDLE_GENERATION);
    assert_eq!(
        binding.secret_ref,
        staged_secret_ref_for_attempt(&AuthorizationAttemptId {
            value: ATTEMPT.to_owned()
        })
    );

    let mut wrong_context = context_for(&store_ref);
    wrong_context.staged_store_ref = TokenSetRef::new(
        TokenSetLocator::Live {
            owner_id: CredentialOwnerId::new("owner").expect("owner"),
            secret_ref: trogon_secret_store::TokenSetId::new("live").expect("live id"),
        },
        CredentialVersion::initial(),
    );
    let material = TokenSetStagedProbeMaterial::new(
        FakeContext(wrong_context),
        store,
        FakeOpener {
            opened: None,
            error: Some(TokenSetOpenError::KeyDenied),
            bindings: Arc::new(Mutex::new(Vec::new())),
            sealed: Arc::new(Mutex::new(Vec::new())),
        },
    );
    assert_eq!(
        material.open(&admitted(&worker), &stage).await.unwrap_err(),
        StagedProbeAccessError::Denied
    );
}

fn context_for(staged_store_ref: &TokenSetRef) -> StagedProbeContext {
    StagedProbeContext {
        tenant_id: NodeId {
            value: "tenant-node".to_owned(),
        },
        staged_store_ref: staged_store_ref.clone(),
        store_correlation_id: StoreAuditCorrelationId::new("store-correlation").expect("correlation"),
        fence: 1,
    }
}

#[derive(Clone)]
struct FakeIdentityAuthority {
    attempt: AuthorizedAttempt,
    worker_xkey: RequesterXkey,
    supported: bool,
}

impl AccountIdentityAuthority for FakeIdentityAuthority {
    async fn admit_connections(
        &self,
        _caller: &AccountIdentityCaller,
        _attempt: &AttemptRef,
        _correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedAttempt, AuthorityError> {
        Err(AuthorityError::Denied)
    }

    async fn admit_probe(
        &self,
        caller: &AccountIdentityCaller,
        attempt: &AttemptRef,
        correlation_id: &AuditCorrelationId,
    ) -> Result<AuthorizedProbeWorker, AuthorityError> {
        if caller.service().as_str() != PROBE_SERVICE
            || attempt.attempt.as_option() != Some(&self.attempt.attempt_ref)
            || attempt.staged_bundle_ref.as_option() != Some(&self.attempt.staged_bundle_ref)
            || correlation_id != &self.attempt.correlation_id
        {
            return Err(AuthorityError::Denied);
        }
        Ok(AuthorizedProbeWorker {
            attempt: AuthorizedAttempt {
                probe_supported: self.supported,
                ..self.attempt.clone()
            },
            worker_xkey: self.worker_xkey.clone(),
        })
    }
}

fn identity_attempt() -> AuthorizedAttempt {
    let attempt = attempt_ref(1);
    AuthorizedAttempt {
        tenant: tenant(),
        attempt_ref: attempt.attempt.as_option().cloned().expect("attempt"),
        staged_bundle_ref: attempt.staged_bundle_ref.as_option().cloned().expect("staged ref"),
        correlation_id: correlation(),
        attempt_expires_at: UNIX_EPOCH + Duration::from_secs(NOW + 120),
        stage_written_at: UNIX_EPOCH + Duration::from_secs(NOW - 5),
        connector_definition_digest: Digest {
            algorithm: "sha256".to_owned(),
            value: vec![7; 32],
        },
        subject_kind: ProviderSubjectKind::User,
        identity_requirements: IdentityComponentRequirements {
            subject_id: true,
            organization_id: false,
            workspace_id: false,
            installation_id: false,
        },
        boundary: FingerprintBoundary {
            tenant: tenant(),
            custody_project_id: PROJECT.to_owned(),
            owner: IdentityOwner::Project(PROJECT.to_owned()),
            connector_id: "connector-1".to_owned(),
            exact_issuer: "https://issuer.example.invalid".to_owned(),
            app: IdentityAppBoundary::Project {
                project_id: PROJECT.to_owned(),
                provider_app_id: "app-1".to_owned(),
            },
            canonical_resource: None,
            subject_kind: ProviderSubjectKind::User,
        },
        probe_supported: true,
    }
}

#[tokio::test]
async fn account_identity_authority_supplies_the_registered_worker_xkey_pin() {
    let worker = XKey::new();
    let authority = AccountIdentityStagedProbeAuthority::new(FakeIdentityAuthority {
        attempt: identity_attempt(),
        worker_xkey: worker_xkey(&worker),
        supported: true,
    });

    let admitted = authority
        .admit(&caller(PROBE_SERVICE), &attempt_ref(1), &correlation())
        .await
        .expect("admit");
    assert_eq!(admitted.worker_xkey, worker_xkey(&worker));
    assert_eq!(admitted.tenant, tenant());
    authority.recheck(&admitted).await.expect("recheck");

    assert_eq!(
        authority
            .admit(&caller("other"), &attempt_ref(1), &correlation())
            .await
            .unwrap_err(),
        StagedProbeAccessError::Denied
    );

    let unsupported = AccountIdentityStagedProbeAuthority::new(FakeIdentityAuthority {
        attempt: identity_attempt(),
        worker_xkey: worker_xkey(&worker),
        supported: false,
    });
    assert_eq!(
        unsupported
            .admit(&caller(PROBE_SERVICE), &attempt_ref(1), &correlation())
            .await
            .unwrap_err(),
        StagedProbeAccessError::Denied
    );
}
