use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use buffa_types::google::protobuf::Timestamp;
use nkeys::KeyPair;
use trogon_credential_domain::{CredentialOwnerId, RuntimeServiceId};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ConnectionId, ProjectResourceParent,
};
use trogonai_connections_proto::authorization_attempts::state::v1alpha1::AuthorizationAttempt;
use trogonai_connections_proto::authorization_attempts::v1alpha1::{
    AuthorizationAttemptPhase, AuthorizationTarget, ExchangeOrigin,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use super::*;
use crate::stage_custody::material_adapter::{
    HistoryStageWriteContextSource, StageWriteContext, StageWriteContextSource, StagedStoreAssignment,
    StagedStoreAssignmentSource,
};
use crate::stage_custody::ports::StageMethod;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant")
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: ProjectId {
            value: "project-1".to_owned(),
        }
        .into(),
    }
}

fn other_project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: ProjectId {
            value: "project-2".to_owned(),
        }
        .into(),
    }
}

fn attempt_ref(value: &str) -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: AuthorizationAttemptId {
            value: value.to_owned(),
        }
        .into(),
        resource_parent: project().into(),
    }
}

fn caller(tenant: &TenantAccount) -> StageCallerIdentity {
    StageCallerIdentity {
        tenant: tenant.clone(),
        service: RuntimeServiceId::new("connections").expect("service"),
    }
}

fn stage_caller(identity: &StageCallerIdentity) -> StageCaller {
    let subject = format!(
        "{}.secrets.v1.service.{}.SecretExchangeService.GetStagedTokenBundle",
        identity.tenant, identity.service
    );
    StageCaller::from_subject(&subject, StageMethod::GetStagedTokenBundle).expect("stage caller")
}

fn attempt(id: &str, connection: &str, phase: AuthorizationAttemptPhase) -> AuthorizationAttempt {
    AuthorizationAttempt {
        attempt_id: AuthorizationAttemptId { value: id.to_owned() }.into(),
        target: AuthorizationTarget {
            connection_id: ConnectionId {
                value: connection.to_owned(),
            }
            .into(),
            owner: Default::default(),
            connector_release: Default::default(),
            provider_app: Default::default(),
            reconnect: None.into(),
            resource_parent: project().into(),
            own_grant: None.into(),
        }
        .into(),
        request: Default::default(),
        callback: Default::default(),
        capsule_ref: Default::default(),
        expires_at: Timestamp {
            seconds: 4_000,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        phase: phase.into(),
        exchange_origin: ExchangeOrigin {
            host: "provider.example".to_owned(),
            port: 443,
        }
        .into(),
        captured: None.into(),
        authorization_generation: None,
        failure: None.into(),
        resource_parent: project().into(),
    }
}

#[derive(Clone)]
struct FakeAttempts {
    attempts: Arc<Mutex<BTreeMap<String, AuthorizationAttempt>>>,
    calls: Arc<Mutex<usize>>,
}

impl FakeAttempts {
    fn new(attempts: impl IntoIterator<Item = AuthorizationAttempt>) -> Self {
        Self {
            attempts: Arc::new(Mutex::new(
                attempts
                    .into_iter()
                    .map(|attempt| {
                        let id = attempt
                            .attempt_id
                            .as_option()
                            .map(|id| id.value.clone())
                            .expect("attempt id");
                        (id, attempt)
                    })
                    .collect(),
            )),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn replace(&self, attempt: AuthorizationAttempt) {
        let id = attempt
            .attempt_id
            .as_option()
            .map(|id| id.value.clone())
            .expect("attempt id");
        self.attempts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, attempt);
    }
}

impl AttemptStageHistory for FakeAttempts {
    async fn attempt(
        &self,
        _tenant: &TenantAccount,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<Option<AuthorizationAttempt>, StageMaterialAdapterError> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        let id = attempt_ref
            .attempt_id
            .as_option()
            .map(|id| id.value.as_str())
            .unwrap_or_default();
        Ok(self
            .attempts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .cloned())
    }
}

fn source(
    tenant: &TenantAccount,
    caller: &StageCallerIdentity,
    attempts: FakeAttempts,
) -> AttemptStageCredentialContextSource<FakeAttempts> {
    AttemptStageCredentialContextSource::new(tenant.clone(), project(), caller.clone(), attempts)
}

#[tokio::test]
async fn resolves_the_same_context_for_a_new_and_duplicate_attempt() {
    let tenant = tenant();
    let caller = caller(&tenant);
    let attempts = FakeAttempts::new([attempt(
        "attempt-1",
        "connection-1",
        AuthorizationAttemptPhase::Exchanging,
    )]);
    let source = source(&tenant, &caller, attempts);
    let caller_subject = stage_caller(&caller);
    let attempt_ref = attempt_ref("attempt-1");

    let first = source
        .credential_context(&caller_subject, &attempt_ref)
        .await
        .expect("context");
    let duplicate = source
        .credential_context(&caller_subject, &attempt_ref)
        .await
        .expect("duplicate context");

    assert_eq!(first, duplicate);
    assert_eq!(first.caller, caller);
    assert_eq!(first.attempt_ref, attempt_ref);
    assert_eq!(first.token_type, "Bearer");
    assert_ne!(first.fence, 0);
    assert!(first.audit_correlation_id.value.starts_with("stage.audit."));
    assert!(first.store_correlation_id.as_str().starts_with("stage.store."));
    assert_ne!(first.audit_correlation_id.value, first.store_correlation_id.as_str());
}

#[tokio::test]
async fn refuses_a_caller_tenant_project_or_attempt_mismatch() {
    let tenant = tenant();
    let caller = caller(&tenant);
    let attempts = FakeAttempts::new([attempt(
        "attempt-1",
        "connection-1",
        AuthorizationAttemptPhase::Exchanging,
    )]);
    let source = source(&tenant, &caller, attempts.clone());
    let caller_subject = stage_caller(&caller);

    let other_service = StageCallerIdentity {
        tenant: tenant.clone(),
        service: RuntimeServiceId::new("other-service").expect("service"),
    };
    assert!(matches!(
        source
            .credential_context(&stage_caller(&other_service), &attempt_ref("attempt-1"))
            .await,
        Err(StageMaterialAdapterError::Context)
    ));

    let other_tenant = self::tenant();
    let other_tenant_caller = StageCallerIdentity {
        tenant: other_tenant.clone(),
        service: caller.service.clone(),
    };
    assert!(matches!(
        source
            .credential_context(&stage_caller(&other_tenant_caller), &attempt_ref("attempt-1"))
            .await,
        Err(StageMaterialAdapterError::Context)
    ));

    let other_project_ref = AuthorizationAttemptRef {
        attempt_id: attempt_ref("attempt-1").attempt_id,
        resource_parent: other_project().into(),
    };
    assert!(matches!(
        source.credential_context(&caller_subject, &other_project_ref).await,
        Err(StageMaterialAdapterError::Context)
    ));

    attempts.attempts.lock().unwrap_or_else(PoisonError::into_inner).insert(
        "attempt-1".to_owned(),
        attempt("attempt-2", "connection-1", AuthorizationAttemptPhase::Exchanging),
    );
    assert!(matches!(
        source
            .credential_context(&caller_subject, &attempt_ref("attempt-1"))
            .await,
        Err(StageMaterialAdapterError::Context)
    ));
    assert!(matches!(
        source
            .credential_context(&caller_subject, &attempt_ref("missing"))
            .await,
        Err(StageMaterialAdapterError::Context)
    ));
}

#[tokio::test]
async fn refuses_an_attempt_without_the_write_ahead_exchange_origin() {
    let tenant = tenant();
    let caller = caller(&tenant);
    let mut pending = attempt("attempt-1", "connection-1", AuthorizationAttemptPhase::CallbackClaimed);
    pending.exchange_origin = None.into();
    let source = source(&tenant, &caller, FakeAttempts::new([pending]));

    assert!(matches!(
        source
            .credential_context(&stage_caller(&caller), &attempt_ref("attempt-1"))
            .await,
        Err(StageMaterialAdapterError::Context)
    ));
}

#[tokio::test]
async fn recovery_replays_the_same_context_after_the_attempt_advances() {
    let tenant = tenant();
    let caller = caller(&tenant);
    let attempts = FakeAttempts::new([attempt(
        "attempt-1",
        "connection-1",
        AuthorizationAttemptPhase::Exchanging,
    )]);
    let source = source(&tenant, &caller, attempts.clone());
    let caller_subject = stage_caller(&caller);
    let attempt_ref = attempt_ref("attempt-1");
    let staged = source
        .credential_context(&caller_subject, &attempt_ref)
        .await
        .expect("stage context");

    let mut completed = attempt("attempt-1", "connection-1", AuthorizationAttemptPhase::Completed);
    completed.authorization_generation = Some(1);
    attempts.replace(completed);

    let recovered = source
        .credential_context(&caller_subject, &attempt_ref)
        .await
        .expect("recovery context");
    assert_eq!(recovered, staged);
}

#[tokio::test]
async fn different_attempts_do_not_share_a_fence_or_correlation() {
    let tenant = tenant();
    let caller = caller(&tenant);
    let source = source(
        &tenant,
        &caller,
        FakeAttempts::new([
            attempt("attempt-1", "connection-1", AuthorizationAttemptPhase::Exchanging),
            attempt("attempt-2", "connection-1", AuthorizationAttemptPhase::Exchanging),
        ]),
    );
    let caller_subject = stage_caller(&caller);

    let first = source
        .credential_context(&caller_subject, &attempt_ref("attempt-1"))
        .await
        .expect("first");
    let second = source
        .credential_context(&caller_subject, &attempt_ref("attempt-2"))
        .await
        .expect("second");

    assert_ne!(first.fence, second.fence);
    assert_ne!(first.audit_correlation_id, second.audit_correlation_id);
    assert_ne!(first.store_correlation_id, second.store_correlation_id);
}

#[derive(Clone)]
struct FixedAssignment {
    caller: StageCallerIdentity,
    parent: ProjectResourceParent,
    owner: CredentialOwnerId,
}

impl StagedStoreAssignmentSource for FixedAssignment {
    async fn assignment(
        &self,
        caller: &StageCaller,
        attempt_ref: &AuthorizationAttemptRef,
    ) -> Result<StagedStoreAssignment, StageMaterialAdapterError> {
        if caller.tenant() != &self.caller.tenant
            || caller.service() != &self.caller.service
            || attempt_ref.resource_parent.as_option() != Some(&self.parent)
        {
            return Err(StageMaterialAdapterError::Context);
        }
        Ok(StagedStoreAssignment {
            caller: self.caller.clone(),
            attempt_ref: attempt_ref.clone(),
            owner_id: self.owner.clone(),
        })
    }
}

#[tokio::test]
async fn history_write_context_composes_with_the_production_credential_source() {
    let tenant = tenant();
    let caller = caller(&tenant);
    let attempts = FakeAttempts::new([attempt(
        "attempt-1",
        "connection-1",
        AuthorizationAttemptPhase::Exchanging,
    )]);
    let source = source(&tenant, &caller, attempts.clone());
    let assignment = FixedAssignment {
        caller: caller.clone(),
        parent: project(),
        owner: CredentialOwnerId::new("custody-owner").expect("owner"),
    };
    let contexts = HistoryStageWriteContextSource::new(
        NodeId {
            value: "tenant-node".to_owned(),
        },
        attempts.clone(),
        assignment,
        source,
    );
    let caller_subject = stage_caller(&caller);
    let attempt_ref = attempt_ref("attempt-1");

    let context = contexts
        .write_context(&caller_subject, &attempt_ref)
        .await
        .expect("write context");
    assert_eq!(context.caller, caller);
    assert_eq!(context.attempt_ref, attempt_ref);
    assert_eq!(context.connection_id.value, "connection-1");
    assert_eq!(context.token_type, "Bearer");
    assert_ne!(context.fence, 0);
    assert!(context.audit_correlation_id.value.starts_with("stage.audit."));
    assert!(context.store_correlation_id.as_str().starts_with("stage.store."));
    assert!(matches!(
        context.staged_store_ref.locator(),
        trogon_secret_store::TokenSetLocator::Staged { attempt_id, .. }
            if attempt_id.as_str() == "attempt-1"
    ));

    let mut completed = attempt("attempt-1", "connection-1", AuthorizationAttemptPhase::Completed);
    completed.authorization_generation = Some(1);
    attempts.replace(completed);
    let recovered: StageWriteContext = contexts
        .write_context(&caller_subject, &attempt_ref)
        .await
        .expect("recovery context");
    assert_eq!(recovered, context);
}
