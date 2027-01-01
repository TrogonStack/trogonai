use std::sync::{Arc, Mutex, PoisonError};

use buffa::MessageField;
use nkeys::KeyPair;
use trogon_connector_control::authorization_attempts::AuthorizationAttemptState;
use trogon_connector_control::connections::ConnectionState;
use trogon_connector_control::provider_account_claims::{ProviderAccountClaimState, claim_id_for_fingerprint};
use trogon_credential_domain::RuntimeServiceId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, CredentialBinding, CredentialRoleName,
    GrantedAuthority, ProjectResourceParent, ProviderAccount, ProviderAccountClaimId, ProviderAccountFingerprint,
    StageDiscardTerminalOutcome, StagePromotionBinding, StagePromotionProtection,
};
use trogonai_connections_proto::account_claims::state::v1alpha1::{
    ProviderAccountClaim, State as ClaimState, state as claim_state,
};
use trogonai_connections_proto::account_claims::v1alpha1::ProviderAccountClaimLifecycle;
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::{
    AuthorizationAttempt, State as AttemptState, state as attempt_state,
};
use trogonai_connections_proto::authorization_attempts::v1alpha1::{
    AuthorizationAttemptPhase, AuthorizationTarget, BrowserBindingDigest, CallbackBinding, CapturedAuthority,
    Reconnect, SessionInitiatorBinding, StateNonceId, StateSigningKeyVersion,
};
use trogonai_connections_proto::connections::state::v1alpha1::{
    Connection, State as ConnectionStateProto, state as connection_state,
};
use trogonai_connections_proto::connections::v1alpha1::{AuthorizationRecord, ConnectionLifecycle};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};

use super::*;
use crate::capsule::{CapsuleRegistryError, CapsuleServiceRegistry, RegisteredCapsuleBroker, RegisteredCapsuleService};

type AttemptRead = (AuthorizationAttemptState, Option<u64>);
type ConnectionRead = (ConnectionState, Option<u64>);
type ClaimRead = (ProviderAccountClaimState, Option<u64>);
type Shared<T> = Arc<Mutex<Option<T>>>;

#[derive(Clone, Default)]
struct FakeHistory {
    attempt: Shared<AttemptRead>,
    connection: Shared<ConnectionRead>,
    claim: Shared<ClaimRead>,
}

impl FakeHistory {
    fn new(
        attempt: AuthorizationAttemptState,
        revision: u64,
        connection: ConnectionState,
        claim: ProviderAccountClaimState,
    ) -> Self {
        Self {
            attempt: Arc::new(Mutex::new(Some((attempt, Some(revision))))),
            connection: Arc::new(Mutex::new(Some((connection, Some(1))))),
            claim: Arc::new(Mutex::new(Some((claim, Some(1))))),
        }
    }

    fn without_claim(mut self) -> Self {
        self.claim = Arc::new(Mutex::new(Some((ProviderAccountClaimState::default(), None))));
        self
    }
}

impl StageAuthorityHistory for FakeHistory {
    async fn attempt(
        &self,
        _parent: &ProjectResourceParent,
        _attempt_id: &str,
    ) -> Result<(AuthorizationAttemptState, Option<u64>), StageError> {
        Ok(self
            .attempt
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default())
    }

    async fn connection(
        &self,
        _parent: &ProjectResourceParent,
        _connection_id: &str,
    ) -> Result<(ConnectionState, Option<u64>), StageError> {
        Ok(self
            .connection
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default())
    }

    async fn claim(
        &self,
        _parent: &ProjectResourceParent,
        _claim_id: &ProviderAccountClaimId,
    ) -> Result<(ProviderAccountClaimState, Option<u64>), StageError> {
        Ok(self
            .claim
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default())
    }
}

#[derive(Clone)]
struct FakeRegistry {
    result: Result<RuntimeServiceId, CapsuleRegistryError>,
}

impl FakeRegistry {
    fn service(service: &str) -> Self {
        Self {
            result: Ok(RuntimeServiceId::new(service).expect("service id")),
        }
    }

    fn unavailable() -> Self {
        Self {
            result: Err(CapsuleRegistryError::Unavailable),
        }
    }
}

impl CapsuleServiceRegistry for FakeRegistry {
    async fn connections_service(
        &self,
        _tenant: &TenantAccount,
    ) -> Result<RegisteredCapsuleService, CapsuleRegistryError> {
        self.result
            .clone()
            .map(RegisteredCapsuleService::new)
            .map_err(|error| match error {
                CapsuleRegistryError::NotFound => CapsuleRegistryError::NotFound,
                CapsuleRegistryError::Unavailable => CapsuleRegistryError::Unavailable,
            })
    }

    async fn broker(&self, _tenant: &TenantAccount) -> Result<RegisteredCapsuleBroker, CapsuleRegistryError> {
        Err(CapsuleRegistryError::Unavailable)
    }
}

fn tenant_account() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant")
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-1".to_owned(),
        }),
    }
}

fn connection_id() -> ConnectionId {
    ConnectionId {
        value: "connection-1".to_owned(),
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

fn fingerprint() -> ProviderAccountFingerprint {
    ProviderAccountFingerprint {
        value: vec![7; 32],
        generation: 1,
    }
}

fn account() -> ProviderAccount {
    ProviderAccount {
        fingerprint: MessageField::some(fingerprint()),
        ..Default::default()
    }
}

fn claim_id() -> ProviderAccountClaimId {
    claim_id_for_fingerprint(&fingerprint()).expect("canonical claim id")
}

fn live_ref() -> SecretRef {
    SecretRef { id: "c".repeat(43) }
}

fn staged_ref() -> SecretVersionRef {
    SecretVersionRef {
        secret: MessageField::some(staged_secret_ref_for_attempt(&attempt_id())),
        version: 1,
    }
}

fn callback() -> CallbackBinding {
    CallbackBinding {
        state_nonce_id: MessageField::some(StateNonceId {
            value: "nonce-1".to_owned(),
        }),
        state_signing_version: MessageField::some(StateSigningKeyVersion { value: 1 }),
        browser_binding_digest: MessageField::some(BrowserBindingDigest { value: vec![1; 32] }),
        initiator_binding: MessageField::some(SessionInitiatorBinding {
            key_version: 1,
            digest: vec![2; 32],
        }),
    }
}

fn fresh_target() -> AuthorizationTarget {
    AuthorizationTarget {
        connection_id: MessageField::some(connection_id()),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn reconnect_target(expected_generation: u64) -> AuthorizationTarget {
    AuthorizationTarget {
        connection_id: MessageField::some(connection_id()),
        reconnect: MessageField::some(Reconnect {
            expected_authorization_generation: expected_generation,
            expected_fingerprint: MessageField::some(fingerprint()),
        }),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn captured() -> CapturedAuthority {
    CapturedAuthority {
        staged_bundle_ref: MessageField::some(staged_ref()),
        provider_account: MessageField::some(account()),
        granted_authority: MessageField::some(GrantedAuthority::default()),
        resource_parent: MessageField::some(project()),
    }
}

fn attempt(
    phase: AuthorizationAttemptPhase,
    target: AuthorizationTarget,
    captured: Option<CapturedAuthority>,
) -> AuthorizationAttempt {
    AuthorizationAttempt {
        attempt_id: MessageField::some(attempt_id()),
        target: MessageField::some(target),
        callback: MessageField::some(callback()),
        phase: phase.into(),
        captured: captured.map(MessageField::some).unwrap_or_default(),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn attempt_state(attempt: AuthorizationAttempt) -> AuthorizationAttemptState {
    AuthorizationAttemptState(AttemptState {
        state: Some(attempt_state::State::Present(Box::new(attempt))),
    })
}

fn connection(lifecycle: ConnectionLifecycle, authorization: Option<AuthorizationRecord>) -> Connection {
    Connection {
        id: MessageField::some(connection_id()),
        lifecycle: lifecycle.into(),
        authorization: authorization.map(MessageField::some).unwrap_or_default(),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn connection_state(connection: Connection) -> ConnectionState {
    ConnectionState(ConnectionStateProto {
        state: Some(connection_state::State::Present(Box::new(connection))),
    })
}

fn claim(lifecycle: ProviderAccountClaimLifecycle, holding_attempt: bool) -> ProviderAccountClaim {
    ProviderAccountClaim {
        claim_id: MessageField::some(claim_id()),
        fingerprint: MessageField::some(fingerprint()),
        lifecycle: lifecycle.into(),
        holder: MessageField::some(connection_id()),
        holding_attempt_id: if holding_attempt {
            MessageField::some(attempt_id())
        } else {
            MessageField::none()
        },
        resource_parent: MessageField::some(project()),
        ..Default::default()
    }
}

fn claim_state(claim: ProviderAccountClaim) -> ProviderAccountClaimState {
    ProviderAccountClaimState(ClaimState {
        state: Some(claim_state::State::Present(Box::new(claim))),
    })
}

fn protection(generation: u64) -> StagePromotionProtection {
    StagePromotionProtection {
        binding: MessageField::some(StagePromotionBinding {
            attempt_ref: MessageField::some(attempt_ref()),
            staged_bundle_ref: MessageField::some(staged_ref()),
            connection_id: MessageField::some(connection_id()),
            authorization_generation: generation,
        }),
        stage_stream_revision: 1,
    }
}

fn authorization(generation: u64, protection: &StagePromotionProtection) -> AuthorizationRecord {
    AuthorizationRecord {
        provider_account: MessageField::some(account()),
        account_claim_id: MessageField::some(claim_id()),
        bindings: vec![CredentialBinding {
            role: MessageField::some(CredentialRoleName {
                value: "access".to_owned(),
            }),
            secret_ref: MessageField::some(live_ref()),
            binding_generation: 42,
            borrowed: false,
        }],
        authorization_generation: generation,
        attempt_id: MessageField::some(attempt_id()),
        stage_promotion_protection: MessageField::some(protection.clone()),
        ..Default::default()
    }
}

fn caller(tenant: &TenantAccount, service: &str) -> StageCaller {
    let subject = format!(
        "{}.secrets.v1.service.{service}.SecretExchangeService.GetStagedTokenBundle",
        tenant.as_str()
    );
    StageCaller::from_subject(&subject, super::super::StageMethod::GetStagedTokenBundle).expect("caller")
}

fn authority_for(
    tenant: TenantAccount,
    history: FakeHistory,
    registry: FakeRegistry,
) -> ConnectorStageAuthority<FakeHistory, FakeRegistry> {
    ConnectorStageAuthority::from_history(tenant, project(), registry, history)
}

#[tokio::test]
async fn admit_binds_the_registered_service_and_returns_exact_fresh_facts() {
    let tenant = tenant_account();
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::Exchanging,
            fresh_target(),
            Some(captured()),
        )),
        4,
        connection_state(connection(ConnectionLifecycle::Pending, None)),
        claim_state(claim(ProviderAccountClaimLifecycle::Held, true)),
    );
    let authority = authority_for(tenant.clone(), history, FakeRegistry::service("connections"));

    let facts = authority
        .admit(&caller(&tenant, "connections"), &attempt_ref())
        .await
        .expect("admit");

    assert_eq!(facts.attempt_ref, attempt_ref());
    assert_eq!(
        facts.target,
        StageTarget::Fresh {
            connection_id: connection_id()
        }
    );
    assert_eq!(facts.captured_staged_ref, Some(staged_ref()));
    assert_eq!(facts.claim, StageClaimState::Held);
    assert_eq!(facts.terminal, None);
}

#[tokio::test]
async fn admit_rejects_unregistered_service_wrong_tenant_and_wrong_project() {
    let tenant = tenant_account();
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::Exchanging,
            fresh_target(),
            Some(captured()),
        )),
        4,
        connection_state(connection(ConnectionLifecycle::Pending, None)),
        claim_state(claim(ProviderAccountClaimLifecycle::Held, true)),
    );
    let authority = authority_for(tenant.clone(), history.clone(), FakeRegistry::service("connections"));
    assert_eq!(
        authority.admit(&caller(&tenant, "other"), &attempt_ref()).await.err(),
        Some(StageError::Denied)
    );
    assert_eq!(
        authority
            .admit(&caller(&tenant_account(), "connections"), &attempt_ref())
            .await
            .err(),
        Some(StageError::Denied)
    );

    let mut other_project = attempt_ref();
    other_project.resource_parent = MessageField::some(ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project-2".to_owned(),
        }),
    });
    assert_eq!(
        authority
            .admit(&caller(&tenant, "connections"), &other_project)
            .await
            .err(),
        Some(StageError::Denied)
    );

    let unavailable = authority_for(tenant.clone(), history, FakeRegistry::unavailable());
    assert!(matches!(
        unavailable.admit(&caller(&tenant, "connections"), &attempt_ref()).await,
        Err(StageError::Unavailable(_))
    ));
}

#[tokio::test]
async fn reconnect_facts_use_attempt_generation_not_credential_binding_generation() {
    let tenant = tenant_account();
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::Exchanging,
            reconnect_target(7),
            Some(captured()),
        )),
        4,
        connection_state(connection(
            ConnectionLifecycle::Active,
            Some(authorization(7, &protection(8))),
        )),
        claim_state(claim(ProviderAccountClaimLifecycle::Bound, false)),
    );
    let authority = authority_for(tenant.clone(), history, FakeRegistry::service("connections"));

    let facts = authority
        .admit(&caller(&tenant, "connections"), &attempt_ref())
        .await
        .expect("admit reconnect");

    assert_eq!(
        facts.target,
        StageTarget::Reconnect {
            connection_id: connection_id(),
            live_secret_ref: live_ref(),
            authorization_generation: 8,
        }
    );
    assert_ne!(facts.target.authorization_generation(), 42);
    assert_eq!(facts.claim, StageClaimState::Bound);
}

#[tokio::test]
async fn a_terminal_attempt_exposes_terminal_facts_but_cannot_be_protected() {
    let tenant = tenant_account();
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::Failed,
            fresh_target(),
            Some(captured()),
        )),
        9,
        connection_state(connection(ConnectionLifecycle::Pending, None)),
        claim_state(claim(ProviderAccountClaimLifecycle::Bound, false)),
    );
    let authority = authority_for(tenant.clone(), history, FakeRegistry::service("connections"));

    let facts = authority
        .admit(&caller(&tenant, "connections"), &attempt_ref())
        .await
        .expect("terminal facts");

    assert_eq!(facts.claim, StageClaimState::Missing);
    assert_eq!(
        facts.terminal,
        Some(StageTerminalAttempt {
            revision: 9,
            outcome: StageDiscardTerminalOutcome::Failed,
        })
    );
    assert!(
        authority
            .activation(&protection(1))
            .await
            .expect("activation")
            .is_none()
    );
}

#[tokio::test]
async fn activation_requires_exact_committed_evidence_and_live_binding() {
    let tenant = tenant_account();
    let protection = protection(1);
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::OutcomeUnknown,
            fresh_target(),
            Some(captured()),
        )),
        4,
        connection_state(connection(
            ConnectionLifecycle::Active,
            Some(authorization(1, &protection)),
        )),
        claim_state(claim(ProviderAccountClaimLifecycle::Bound, false)),
    );
    let authority = authority_for(tenant, history, FakeRegistry::service("connections"));

    let activation = authority
        .activation(&protection)
        .await
        .expect("activation")
        .expect("committed");

    assert_eq!(activation.connection_id, connection_id());
    assert_eq!(activation.attempt_id, attempt_id());
    assert_eq!(activation.authorization_generation, 1);
    assert_eq!(activation.live_secret_ref, live_ref());

    let mut wrong = protection.clone();
    wrong.stage_stream_revision += 1;
    assert!(authority.activation(&wrong).await.expect("activation").is_none());
}

#[tokio::test]
async fn activation_rejects_mixed_live_bindings_and_unbound_claims() {
    let tenant = tenant_account();
    let protection = protection(1);
    let mut committed = authorization(1, &protection);
    committed.bindings.push(CredentialBinding {
        role: MessageField::some(CredentialRoleName {
            value: "other".to_owned(),
        }),
        secret_ref: MessageField::some(SecretRef { id: "d".repeat(43) }),
        binding_generation: 1,
        borrowed: false,
    });
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::OutcomeUnknown,
            fresh_target(),
            Some(captured()),
        )),
        4,
        connection_state(connection(ConnectionLifecycle::Active, Some(committed))),
        claim_state(claim(ProviderAccountClaimLifecycle::Bound, false)),
    );
    let authority = authority_for(tenant.clone(), history, FakeRegistry::service("connections"));
    assert!(matches!(
        authority.activation(&protection).await,
        Err(StageError::Refused(_))
    ));

    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::OutcomeUnknown,
            fresh_target(),
            Some(captured()),
        )),
        4,
        connection_state(connection(
            ConnectionLifecycle::Active,
            Some(authorization(1, &protection)),
        )),
        claim_state(claim(ProviderAccountClaimLifecycle::Held, true)),
    );
    let authority = authority_for(tenant, history, FakeRegistry::service("connections"));
    assert!(authority.activation(&protection).await.expect("activation").is_none());
}

#[tokio::test]
async fn a_stale_reconnect_target_fails_closed() {
    let tenant = tenant_account();
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::Exchanging,
            reconnect_target(2),
            Some(captured()),
        )),
        4,
        connection_state(connection(
            ConnectionLifecycle::Active,
            Some(authorization(9, &protection(10))),
        )),
        claim_state(claim(ProviderAccountClaimLifecycle::Bound, false)),
    );
    let authority = authority_for(tenant.clone(), history, FakeRegistry::service("connections"));
    assert!(matches!(
        authority.admit(&caller(&tenant, "connections"), &attempt_ref()).await,
        Err(StageError::Refused(_))
    ));
}

#[tokio::test]
async fn an_incomplete_callback_nonce_binding_fails_closed() {
    let tenant = tenant_account();
    let mut attempt = attempt(AuthorizationAttemptPhase::Exchanging, fresh_target(), Some(captured()));
    attempt.callback.as_option_mut().expect("callback").state_nonce_id = MessageField::none();
    let history = FakeHistory::new(
        attempt_state(attempt),
        4,
        connection_state(connection(ConnectionLifecycle::Pending, None)),
        claim_state(claim(ProviderAccountClaimLifecycle::Held, true)),
    );
    let authority = authority_for(tenant.clone(), history, FakeRegistry::service("connections"));
    assert!(matches!(
        authority.admit(&caller(&tenant, "connections"), &attempt_ref()).await,
        Err(StageError::Refused(_))
    ));
}

#[tokio::test]
async fn a_missing_claim_is_missing_not_an_implicit_allow() {
    let tenant = tenant_account();
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::Exchanging,
            fresh_target(),
            Some(captured()),
        )),
        4,
        connection_state(connection(ConnectionLifecycle::Pending, None)),
        ProviderAccountClaimState::default(),
    )
    .without_claim();
    let authority = authority_for(tenant.clone(), history, FakeRegistry::service("connections"));
    let facts = authority
        .admit(&caller(&tenant, "connections"), &attempt_ref())
        .await
        .expect("admit");
    assert_eq!(facts.claim, StageClaimState::Missing);
}

#[tokio::test]
async fn activation_rejects_zero_generation_and_revision() {
    let tenant = tenant_account();
    let history = FakeHistory::new(
        attempt_state(attempt(
            AuthorizationAttemptPhase::OutcomeUnknown,
            fresh_target(),
            Some(captured()),
        )),
        4,
        connection_state(connection(
            ConnectionLifecycle::Active,
            Some(authorization(1, &protection(1))),
        )),
        claim_state(claim(ProviderAccountClaimLifecycle::Bound, false)),
    );
    let authority = authority_for(tenant, history, FakeRegistry::service("connections"));
    let mut zero = protection(1);
    zero.stage_stream_revision = 0;
    assert!(matches!(authority.activation(&zero).await, Err(StageError::Invalid(_))));
}
