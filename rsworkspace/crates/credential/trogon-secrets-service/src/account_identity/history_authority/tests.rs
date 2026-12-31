use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use buffa::MessageField;
use nkeys::{KeyPair, XKey};
use trogon_credential_domain::RuntimeServiceId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, ConnectorId, ConnectorReleaseId,
    ConnectorReleaseRef, Digest, Issuer, ProjectResourceParent, ProviderAccount, ProviderAccountFingerprint,
    ProviderAppId, ProviderAppParent, ProviderAppRef, ProviderSubjectKind, connection_owner, provider_app_parent,
};
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{
    AuthorizationAttemptPhase, AuthorizationRequest, AuthorizationTarget,
};
use trogonai_connections_proto::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, IdentityProbe, IdentityProbeField,
    ProviderAccountAttribute, identity_probe,
};
use trogonai_connections_proto::connections::state::v1alpha1::Connection;
use trogonai_connections_proto::connections::v1alpha1::{
    Authentication, CommittedConfiguration, ConnectionConfiguration, ConnectionLifecycle, OAuthAuthorizationGrant,
    authentication,
};
use trogonai_connections_proto::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_connections_proto::provider_apps::v1alpha1::{
    OAuthClientApp, ProviderAppKind, ProviderAppLifecycle, ProviderAppOrigin, provider_app_kind,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_exchange_proto::v1alpha1::AttemptRef;

use super::*;
use crate::account_identity::AccountIdentityMethod;
use crate::capsule::{CapsuleRegistryError, RegisteredCapsuleService};
use crate::stage_custody::StagedLifecycle;

const PROJECT: &str = "project-1";
const NOW_SECS: u64 = 1_800_000_000;

#[derive(Clone, Default)]
struct FakeHistory {
    snapshot: Arc<Mutex<Option<AccountIdentityHistorySnapshot>>>,
    failure: Arc<Mutex<Option<AccountIdentityAuthorityOwner>>>,
    calls: Arc<AtomicUsize>,
}

impl FakeHistory {
    fn new(snapshot: AccountIdentityHistorySnapshot) -> Self {
        Self {
            snapshot: Arc::new(Mutex::new(Some(snapshot))),
            ..Self::default()
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl AccountIdentityHistory for FakeHistory {
    async fn load(
        &self,
        _parent: &ProjectResourceParent,
        _attempt_ref: &AuthorizationAttemptRef,
        _staged_bundle_ref: &SecretVersionRef,
    ) -> Result<Option<AccountIdentityHistorySnapshot>, AccountIdentityHistoryError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(owner) = *self.failure.lock().unwrap_or_else(PoisonError::into_inner) {
            return Err(AccountIdentityHistoryError::Unavailable(owner));
        }
        Ok(self.snapshot.lock().unwrap_or_else(PoisonError::into_inner).clone())
    }
}

#[derive(Clone)]
struct FakeCallers {
    result: Result<RuntimeServiceId, CapsuleRegistryError>,
    calls: Arc<AtomicUsize>,
}

impl FakeCallers {
    fn service(service: &str) -> Self {
        Self {
            result: Ok(service_id(service)),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn error(error: CapsuleRegistryError) -> Self {
        Self {
            result: Err(error),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl AccountIdentityCallerRegistry for FakeCallers {
    async fn connections_service(
        &self,
        _tenant: &TenantAccount,
    ) -> Result<RegisteredCapsuleService, CapsuleRegistryError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.clone().map(RegisteredCapsuleService::new)
    }
}

#[derive(Clone)]
struct FakeWorkers {
    result: Result<RegisteredAccountIdentityProbeWorker, AccountIdentityProbeWorkerRegistryError>,
    calls: Arc<AtomicUsize>,
}

impl FakeWorkers {
    fn service(service: &str, xkey: RequesterXkey) -> Self {
        Self {
            result: Ok(RegisteredAccountIdentityProbeWorker::new(service_id(service), xkey)),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn error(error: AccountIdentityProbeWorkerRegistryError) -> Self {
        Self {
            result: Err(error),
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl AccountIdentityProbeWorkerRegistry for FakeWorkers {
    async fn probe_worker(
        &self,
        _tenant: &TenantAccount,
    ) -> Result<RegisteredAccountIdentityProbeWorker, AccountIdentityProbeWorkerRegistryError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.result.clone()
    }
}

fn service_id(value: &str) -> RuntimeServiceId {
    RuntimeServiceId::new(value).expect("service id")
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant")
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: PROJECT.to_owned(),
        }),
    }
}

fn attempt_id() -> AuthorizationAttemptId {
    AuthorizationAttemptId {
        value: "attempt-1".to_owned(),
    }
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(attempt_id()),
        resource_parent: MessageField::some(project()),
    }
}

fn staged_ref() -> SecretVersionRef {
    SecretVersionRef {
        secret: MessageField::some(staged_secret_ref_for_attempt(&attempt_id())),
        version: 1,
    }
}

fn wire_attempt() -> AttemptRef {
    AttemptRef {
        attempt: MessageField::some(attempt_ref()),
        staged_bundle_ref: MessageField::some(staged_ref()),
    }
}

fn correlation() -> AuditCorrelationId {
    post_exchange_correlation(&attempt_id())
}

fn issuer() -> Issuer {
    Issuer {
        value: "https://issuer.example.invalid".to_owned(),
    }
}

fn owner() -> trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionOwner {
    trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionOwner {
        owner: Some(connection_owner::Owner::Project(Box::new(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectOwner {
                project_id: MessageField::some(ProjectId {
                    value: PROJECT.to_owned(),
                }),
            },
        ))),
    }
}

fn definition() -> ConnectorDefinition {
    ConnectorDefinition {
        authentication_methods: vec![AuthenticationMethod::OauthAuthorizationCode.into()],
        oauth: MessageField::some(Default::default()),
        identity_probe: MessageField::some(IdentityProbe {
            subject_kind: ProviderSubjectKind::User.into(),
            fields: vec![
                IdentityProbeField {
                    response_field: "/id".to_owned(),
                    attribute: ProviderAccountAttribute::AccountId.into(),
                },
                IdentityProbeField {
                    response_field: "/subject".to_owned(),
                    attribute: ProviderAccountAttribute::SubjectId.into(),
                },
            ],
            request: Some(identity_probe::Request::HttpGet(Box::default())),
        }),
        ..Default::default()
    }
}

fn release_ref() -> ConnectorReleaseRef {
    let definition = definition();
    let bytes = definition.encode_to_vec();
    ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "release-1".to_owned(),
        }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }),
        resource_parent: MessageField::some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: "connector-1".to_owned(),
                }),
            },
        ),
    }
}

fn release() -> ConnectorRelease {
    let definition = definition();
    let bytes = definition.encode_to_vec();
    ConnectorRelease {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "release-1".to_owned(),
        }),
        definition: MessageField::some(definition),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }),
        definition_bytes: bytes,
        standing: ConnectorReleaseStanding::Published.into(),
        resource_parent: MessageField::some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: "connector-1".to_owned(),
                }),
            },
        ),
        ..Default::default()
    }
}

fn app_parent() -> ProviderAppParent {
    ProviderAppParent {
        scope: Some(provider_app_parent::Scope::Project(Box::new(project()))),
    }
}

fn app_ref() -> ProviderAppRef {
    ProviderAppRef {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app-1".to_owned(),
        }),
        resource_parent: MessageField::some(app_parent()),
    }
}

fn app() -> ProviderApp {
    ProviderApp {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app-1".to_owned(),
        }),
        origin: ProviderAppOrigin::CustomerSupplied.into(),
        connector_id: MessageField::some(ConnectorId {
            value: "connector-1".to_owned(),
        }),
        issuer: MessageField::some(issuer()),
        lifecycle: ProviderAppLifecycle::Active.into(),
        kind: MessageField::some(ProviderAppKind {
            kind: Some(provider_app_kind::Kind::OauthClient(Box::new(OAuthClientApp {
                client_id: "client-1".to_owned(),
                issuer: MessageField::some(issuer()),
                ..Default::default()
            }))),
        }),
        resource_parent: MessageField::some(app_parent()),
        ..Default::default()
    }
}

fn target() -> AuthorizationTarget {
    AuthorizationTarget {
        connection_id: MessageField::some(ConnectionId {
            value: "connection-1".to_owned(),
        }),
        owner: MessageField::some(owner()),
        connector_release: MessageField::some(release_ref()),
        provider_app: MessageField::some(app_ref()),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn request() -> AuthorizationRequest {
    AuthorizationRequest {
        expected_issuer: MessageField::some(issuer()),
        ..Default::default()
    }
}

fn attempt() -> AuthorizationAttempt {
    AuthorizationAttempt {
        attempt_id: MessageField::some(attempt_id()),
        target: MessageField::some(target()),
        request: MessageField::some(request()),
        expires_at: MessageField::some(buffa_types::google::protobuf::Timestamp {
            seconds: (NOW_SECS + 300) as i64,
            ..Default::default()
        }),
        phase: AuthorizationAttemptPhase::Exchanging.into(),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn stage() -> AccountIdentityStage {
    AccountIdentityStage {
        attempt_ref: attempt_ref(),
        staged_bundle_ref: staged_ref(),
        connection_id: ConnectionId {
            value: "connection-1".to_owned(),
        },
        resource_parent: credential_parent(&project()),
        written_at: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS - 10),
        lifecycle: StagedLifecycle::Staged,
        protected: false,
    }
}

fn connection() -> Connection {
    Connection {
        id: MessageField::some(ConnectionId {
            value: "connection-1".to_owned(),
        }),
        owner: MessageField::some(owner()),
        lifecycle: ConnectionLifecycle::Pending.into(),
        connector_release_ref: MessageField::some(release_ref()),
        provider_app_ref: MessageField::some(app_ref()),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn provider_account() -> ProviderAccount {
    ProviderAccount {
        subject_kind: ProviderSubjectKind::User.into(),
        fingerprint: MessageField::some(ProviderAccountFingerprint {
            value: vec![7; 32],
            generation: 1,
        }),
        ..Default::default()
    }
}

fn snapshot() -> AccountIdentityHistorySnapshot {
    AccountIdentityHistorySnapshot {
        attempt: attempt(),
        connection: connection(),
        stage: stage(),
        release: release(),
        provider_app: app(),
    }
}

fn worker_xkey() -> RequesterXkey {
    RequesterXkey::parse(&XKey::new().public_key()).expect("worker xkey")
}

fn authority_for(
    tenant: &TenantAccount,
    snapshot: AccountIdentityHistorySnapshot,
) -> ConnectorAccountIdentityAuthority<FakeHistory, FakeCallers, FakeWorkers> {
    ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        FakeWorkers::service("probe-worker", worker_xkey()),
        FakeHistory::new(snapshot),
    )
}

fn caller(tenant: &TenantAccount, service: &str, method: AccountIdentityMethod) -> AccountIdentityCaller {
    let subject = format!(
        "{}.secrets.v1.service.{service}.SecretExchangeService.{}",
        tenant.as_str(),
        method.name()
    );
    AccountIdentityCaller::from_subject(&subject, method).expect("caller")
}

fn oauth_configuration() -> CommittedConfiguration {
    CommittedConfiguration {
        configuration: MessageField::some(ConnectionConfiguration {
            contract_version: "1".to_owned(),
            connector_release_ref: MessageField::some(release_ref()),
            provider_app_ref: MessageField::some(app_ref()),
            actor_subject_kind: ProviderSubjectKind::User.into(),
            authentication: MessageField::some(Authentication {
                method: Some(authentication::Method::OauthAuthorizationGrant(Box::new(
                    OAuthAuthorizationGrant {},
                ))),
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[tokio::test]
async fn probe_admission_uses_registered_worker_and_exact_live_facts() {
    let tenant = tenant();
    let worker_xkey = worker_xkey();
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        FakeWorkers::service("probe-worker", worker_xkey.clone()),
        FakeHistory::new(snapshot()),
    );
    let probe_caller = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );

    let admitted = authority
        .admit_probe(&probe_caller, &wire_attempt(), &correlation())
        .await
        .expect("admitted probe");

    assert_eq!(admitted.worker_xkey, worker_xkey);
    let attempt = admitted.attempt;
    assert_eq!(attempt.tenant, tenant);
    assert_eq!(attempt.attempt_ref, attempt_ref());
    assert_eq!(attempt.staged_bundle_ref, staged_ref());
    assert_eq!(attempt.correlation_id, correlation());
    assert_eq!(
        Some(attempt.connector_definition_digest),
        release_ref().definition_digest.as_option().cloned()
    );
    assert_eq!(attempt.subject_kind, ProviderSubjectKind::User);
    assert_eq!(
        attempt.identity_requirements,
        IdentityComponentRequirements {
            subject_id: true,
            organization_id: false,
            workspace_id: false,
            installation_id: false,
        }
    );
    assert_eq!(attempt.boundary.custody_project_id, PROJECT);
    assert_eq!(attempt.boundary.connector_id, "connector-1");
    assert_eq!(attempt.boundary.exact_issuer, issuer().value);
    assert_eq!(attempt.boundary.canonical_resource, None);
    assert!(attempt.probe_supported);
}

#[tokio::test]
async fn receipt_admission_uses_registered_connections_service() {
    let tenant = tenant();
    let authority = authority_for(&tenant, snapshot());
    let connections = caller(&tenant, "connections", AccountIdentityMethod::GetAccountIdentityReceipt);

    let admitted = authority
        .admit_connections(&connections, &wire_attempt(), &correlation())
        .await
        .expect("admitted receipt read");

    assert_eq!(admitted.attempt_ref, attempt_ref());
    assert_eq!(admitted.staged_bundle_ref, staged_ref());
}

#[tokio::test]
async fn unregistered_wrong_tenant_and_wrong_worker_callers_are_denied_before_history_reads() {
    let tenant = tenant();
    let other_tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).expect("other tenant");
    let method = AccountIdentityMethod::FingerprintAccountIdentity;
    let probe_caller = caller(&tenant, "probe-worker", method);

    let history = FakeHistory::new(snapshot());
    let workers = FakeWorkers::error(AccountIdentityProbeWorkerRegistryError::NotFound);
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        workers.clone(),
        history.clone(),
    );
    assert_eq!(
        authority
            .admit_probe(&probe_caller, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);
    assert_eq!(workers.calls(), 1);

    let history = FakeHistory::new(snapshot());
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        FakeWorkers::service("someone-else", worker_xkey()),
        history.clone(),
    );
    assert_eq!(
        authority
            .admit_probe(&probe_caller, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);

    let history = FakeHistory::new(snapshot());
    let callers = FakeCallers::error(CapsuleRegistryError::NotFound);
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        callers.clone(),
        FakeWorkers::service("probe-worker", worker_xkey()),
        history.clone(),
    );
    let receipt_caller = caller(&tenant, "connections", AccountIdentityMethod::GetAccountIdentityReceipt);
    assert_eq!(
        authority
            .admit_connections(&receipt_caller, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);
    assert_eq!(callers.calls(), 1);

    let history = FakeHistory::new(snapshot());
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        FakeWorkers::service("probe-worker", worker_xkey()),
        history.clone(),
    );
    let foreign = caller(&other_tenant, "probe-worker", method);
    assert_eq!(
        authority
            .admit_probe(&foreign, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);
}

#[tokio::test]
async fn wrong_attempt_stage_or_correlation_is_denied_before_history_reads() {
    let tenant = tenant();
    let probe = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );

    let mut wrong_stage = wire_attempt();
    wrong_stage.staged_bundle_ref = MessageField::some(SecretVersionRef {
        secret: MessageField::some(staged_secret_ref_for_attempt(&attempt_id())),
        version: 2,
    });
    let history = FakeHistory::new(snapshot());
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        FakeWorkers::service("probe-worker", worker_xkey()),
        history.clone(),
    );
    assert_eq!(
        authority.admit_probe(&probe, &wrong_stage, &correlation()).await.err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);

    let mut wrong_secret = wire_attempt();
    wrong_secret.staged_bundle_ref = MessageField::some(SecretVersionRef {
        secret: MessageField::some(SecretRef { id: "b".repeat(43) }),
        version: 1,
    });
    assert_eq!(
        authority.admit_probe(&probe, &wrong_secret, &correlation()).await.err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);

    let wrong_correlation = AuditCorrelationId {
        value: "post-exchange.other".to_owned(),
    };
    assert_eq!(
        authority
            .admit_probe(&probe, &wire_attempt(), &wrong_correlation)
            .await
            .err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);

    let mut wrong_parent = wire_attempt();
    wrong_parent.attempt = MessageField::some(AuthorizationAttemptRef {
        attempt_id: MessageField::some(attempt_id()),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: "project-2".to_owned(),
            }),
        }),
    });
    assert_eq!(
        authority.admit_probe(&probe, &wrong_parent, &correlation()).await.err(),
        Some(AuthorityError::Denied)
    );
    assert_eq!(history.calls(), 0);
}

#[tokio::test]
async fn release_app_digest_owner_and_stage_mismatches_are_denied() {
    let tenant = tenant();
    let probe = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );

    let mut tampered = snapshot();
    tampered.release.definition_bytes[0] ^= 0xff;
    assert_eq!(
        authority_for(&tenant, tampered)
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );

    let mut wrong_app = snapshot();
    wrong_app.provider_app.issuer = MessageField::some(Issuer {
        value: "https://other.example.invalid".to_owned(),
    });
    assert_eq!(
        authority_for(&tenant, wrong_app)
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );

    let mut wrong_owner = snapshot();
    wrong_owner.connection.owner = MessageField::none();
    assert_eq!(
        authority_for(&tenant, wrong_owner)
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );

    let mut wrong_stage = snapshot();
    wrong_stage.stage.staged_bundle_ref.version = 2;
    assert_eq!(
        authority_for(&tenant, wrong_stage)
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );

    let mut wrong_phase = snapshot();
    wrong_phase.attempt.phase = AuthorizationAttemptPhase::Completed.into();
    assert_eq!(
        authority_for(&tenant, wrong_phase)
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );
}

#[tokio::test]
async fn probe_rejects_captured_or_protected_stage_but_receipt_read_allows_recovery() {
    let tenant = tenant();
    let probe = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );
    let receipt = caller(&tenant, "connections", AccountIdentityMethod::GetAccountIdentityReceipt);

    let mut captured = snapshot();
    captured.attempt.captured = MessageField::some(
        trogonai_connections_proto::authorization_attempts::v1alpha1::CapturedAuthority {
            staged_bundle_ref: MessageField::some(staged_ref()),
            provider_account: MessageField::some(provider_account()),
            resource_parent: MessageField::some(project()),
            ..Default::default()
        },
    );
    captured.stage.protected = true;
    captured.connection.lifecycle = ConnectionLifecycle::Active.into();
    captured.connection.configuration = MessageField::some(oauth_configuration());
    captured.connection.authorization =
        MessageField::some(trogonai_connections_proto::connections::v1alpha1::AuthorizationRecord {
            provider_account: MessageField::some(provider_account()),
            authorization_generation: 1,
            attempt_id: MessageField::some(attempt_id()),
            ..Default::default()
        });

    assert_eq!(
        authority_for(&tenant, captured.clone())
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Denied)
    );
    assert!(
        authority_for(&tenant, captured)
            .admit_connections(&receipt, &wire_attempt(), &correlation())
            .await
            .is_ok()
    );

    let mut promoted = snapshot();
    promoted.attempt.captured = MessageField::some(
        trogonai_connections_proto::authorization_attempts::v1alpha1::CapturedAuthority {
            staged_bundle_ref: MessageField::some(staged_ref()),
            provider_account: MessageField::some(provider_account()),
            resource_parent: MessageField::some(project()),
            ..Default::default()
        },
    );
    promoted.stage.lifecycle = StagedLifecycle::Retired;
    promoted.stage.protected = true;
    promoted.connection.lifecycle = ConnectionLifecycle::Active.into();
    promoted.connection.configuration = MessageField::some(oauth_configuration());
    promoted.connection.authorization =
        MessageField::some(trogonai_connections_proto::connections::v1alpha1::AuthorizationRecord {
            provider_account: MessageField::some(provider_account()),
            authorization_generation: 1,
            attempt_id: MessageField::some(attempt_id()),
            ..Default::default()
        });
    assert!(
        authority_for(&tenant, promoted)
            .admit_connections(&receipt, &wire_attempt(), &correlation())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn missing_live_sources_are_typed_and_fail_closed() {
    let tenant = tenant();
    let probe = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );

    let history = FakeHistory::new(snapshot());
    *history.failure.lock().unwrap() = Some(AccountIdentityAuthorityOwner::AuthorizationAttemptSource);
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        FakeWorkers::service("probe-worker", worker_xkey()),
        history,
    );
    assert_eq!(
        authority
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Unavailable(
            AccountIdentityAuthorityOwner::AuthorizationAttemptSource
        ))
    );

    let history = FakeHistory::new(snapshot());
    let authority = ConnectorAccountIdentityAuthority::from_history(
        tenant.clone(),
        project(),
        FakeCallers::service("connections"),
        FakeWorkers::error(AccountIdentityProbeWorkerRegistryError::Unavailable),
        history.clone(),
    );
    assert_eq!(
        authority
            .admit_probe(&probe, &wire_attempt(), &correlation())
            .await
            .err(),
        Some(AuthorityError::Unavailable(
            AccountIdentityAuthorityOwner::ProbeWorkerRegistry
        ))
    );
    assert_eq!(history.calls(), 0);
}

#[tokio::test]
async fn mcp_resource_is_taken_from_the_attempt_and_bound_into_the_fingerprint() {
    let tenant = tenant();
    let resource = trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::CanonicalResourceUri {
        value: "https://mcp.example.invalid/mcp".to_owned(),
    };
    let mut snapshot = snapshot();
    snapshot.attempt.request.as_option_mut().unwrap().resource = MessageField::some(resource.clone());
    let mut definition = definition();
    definition.authentication_methods = vec![AuthenticationMethod::McpOauth.into()];
    let bytes = definition.encode_to_vec();
    snapshot.release.definition = MessageField::some(definition);
    snapshot.release.definition_bytes = bytes.clone();
    snapshot.release.definition_digest = MessageField::some(Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&bytes).to_vec(),
    });
    let release_ref = ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "release-1".to_owned(),
        }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }),
        resource_parent: MessageField::some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: "connector-1".to_owned(),
                }),
            },
        ),
    };
    snapshot.attempt.target.as_option_mut().unwrap().connector_release = MessageField::some(release_ref.clone());
    snapshot.connection.connector_release_ref = MessageField::some(release_ref);

    let authority = authority_for(&tenant, snapshot);
    let probe = caller(
        &tenant,
        "probe-worker",
        AccountIdentityMethod::FingerprintAccountIdentity,
    );
    let admitted = authority
        .admit_probe(&probe, &wire_attempt(), &correlation())
        .await
        .expect("MCP probe admitted");

    assert_eq!(
        admitted.attempt.boundary.canonical_resource.as_deref(),
        Some(resource.value.as_str())
    );
}

#[test]
fn identity_requirements_reject_missing_or_duplicate_fingerprint_inputs() {
    let mut missing_account = definition();
    missing_account.identity_probe.as_option_mut().unwrap().fields = vec![IdentityProbeField {
        response_field: "/subject".to_owned(),
        attribute: ProviderAccountAttribute::SubjectId.into(),
    }];
    assert_eq!(
        identity_requirements(&missing_account).err(),
        Some(AuthorityError::ProbeUnsupported)
    );

    let mut duplicate_account = definition();
    duplicate_account
        .identity_probe
        .as_option_mut()
        .unwrap()
        .fields
        .push(IdentityProbeField {
            response_field: "/other".to_owned(),
            attribute: ProviderAccountAttribute::AccountId.into(),
        });
    assert_eq!(
        identity_requirements(&duplicate_account).err(),
        Some(AuthorityError::ProbeUnsupported)
    );
}
