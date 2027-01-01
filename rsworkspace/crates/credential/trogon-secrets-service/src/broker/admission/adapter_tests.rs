use std::time::{Duration, SystemTime};

use buffa::MessageField;
use trogonai_connection_audit_proto::audit::v1alpha1::{ConnectionAuditFact, connection_audit_fact};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ConnectionUseMode, PrincipalId, ProviderAccount, ProviderAccountClaimId, ProviderAccountFingerprint,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressPermissionPolicy;
use trogonai_connections_proto::account_claims::v1alpha1::ProviderAccountClaimLifecycle;
use trogonai_connections_proto::grants::state::v1alpha1::ConnectionGrant;
use trogonai_connections_proto::grants::v1alpha1::ConnectionGrantLifecycle;
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicyRuleRef;
use trogonai_policy_proto::connection_permissions::state::v1alpha1::InitializedConnectionPermission;
use trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionPermissionParent;

use super::tests::{
    CORRELATION, INVOCATION, PROJECT, caller, connection_ref, context, destination, fixture, grant_ref, node,
    permit_ref, project, request, timestamp,
};
use super::*;

fn invocation_query() -> InvocationQuery {
    InvocationQuery {
        tenant_id: node("tenant-node"),
        grant_ref: grant_ref(),
        invocation_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::InvocationId {
            value: INVOCATION.to_owned(),
        },
        correlation_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::AuditCorrelationId {
            value: CORRELATION.to_owned(),
        },
    }
}

fn audited_invocation_from(state: &super::tests::FakeState) -> AuditedInvocation {
    let evidence = state.invocation.clone();
    let fact = ConnectionAuditFact {
        connection_ref: MessageField::some(evidence.connection_ref.clone()),
        tenant: MessageField::some(evidence.tenant_id.clone()),
        principal: MessageField::some(PrincipalId {
            value: match &evidence.authorized_use {
                InvocationUse::Session(_) => "agent-1".to_owned(),
                InvocationUse::Workload(workload) => workload.principal.spiffe_id.clone(),
            },
        }),
        invocation_id: MessageField::some(evidence.invocation_id.clone()),
        occurred_at: MessageField::some(timestamp(evidence.accepted_at)),
        authorization: Some(match evidence.authorized_use {
            InvocationUse::Session(session) => connection_audit_fact::Authorization::Granted(Box::new(session)),
            InvocationUse::Workload(workload) => {
                connection_audit_fact::Authorization::ModelInference(Box::new(workload))
            }
        }),
        permit_ref: MessageField::some(evidence.permit_ref.clone()),
        delegation: match evidence.delegation.clone() {
            Some(delegation) => MessageField::some(delegation),
            None => MessageField::none(),
        },
        fact: Some(connection_audit_fact::Fact::Accepted(Box::default())),
        proxy_binding_id: match evidence.proxy_binding_id.clone() {
            Some(binding) => MessageField::some(binding),
            None => MessageField::none(),
        },
        mcp_binding_id: evidence.mcp_binding_id.clone().into(),
        mode: Some(evidence.mode.into()),
        authorization_generation: Some(evidence.authorization_generation),
        ..Default::default()
    };
    AuditedInvocation {
        acknowledgement: evidence.acknowledgement,
        fact,
    }
}

fn audited_invocation() -> AuditedInvocation {
    audited_invocation_from(&fixture())
}

#[derive(Clone)]
struct AuditSource(AuditedInvocation);

impl InvocationAuditSource for AuditSource {
    async fn accepted(&self, _query: InvocationQuery) -> Result<AuditedInvocation, AdmissionError> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn an_accepted_audit_fact_becomes_exact_invocation_evidence() {
    let state = fixture();
    let expected = state.invocation.clone();
    let audited = audited_invocation_from(&state);
    let evidence = ConnectionAuditEvidence::new(AuditSource(audited))
        .acknowledgement(invocation_query())
        .await
        .unwrap();
    assert_eq!(evidence, expected);
}

#[tokio::test]
async fn a_completed_or_denied_fact_withdraws_invocation_evidence() {
    for fact in [
        connection_audit_fact::Fact::Completed(Box::default()),
        connection_audit_fact::Fact::Denied(Box::default()),
    ] {
        let mut audited = audited_invocation();
        audited.fact.fact = Some(fact);
        assert_eq!(
            ConnectionAuditEvidence::new(AuditSource(audited))
                .acknowledgement(invocation_query())
                .await
                .err(),
            Some(AdmissionError::Denied("invocation not accepted"))
        );
    }
}

#[tokio::test]
async fn an_audit_fact_from_another_scope_is_refused() {
    let mut audited = audited_invocation();
    audited.fact.tenant = MessageField::some(node("other-tenant"));
    assert!(
        ConnectionAuditEvidence::new(AuditSource(audited))
            .acknowledgement(invocation_query())
            .await
            .is_err()
    );

    let mut audited = audited_invocation();
    audited.fact.invocation_id = MessageField::some(
        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::InvocationId {
            value: "other-invocation".to_owned(),
        },
    );
    assert!(
        ConnectionAuditEvidence::new(AuditSource(audited))
            .acknowledgement(invocation_query())
            .await
            .is_err()
    );

    let mut audited = audited_invocation();
    if let Some(connection_audit_fact::Authorization::Granted(granted)) = audited.fact.authorization.as_mut() {
        granted.grant_ref = MessageField::some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef {
                grant_id: MessageField::some(
                    trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantId {
                        value: "other-grant".to_owned(),
                    },
                ),
                resource_parent: MessageField::some(project(PROJECT)),
            },
        );
    }
    assert!(
        ConnectionAuditEvidence::new(AuditSource(audited))
            .acknowledgement(invocation_query())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_audit_fact_with_the_wrong_mode_binding_or_ack_is_refused() {
    let mut audited = audited_invocation();
    audited.fact.mode = Some(ConnectionUseMode::McpSession.into());
    assert!(
        ConnectionAuditEvidence::new(AuditSource(audited))
            .acknowledgement(invocation_query())
            .await
            .is_err()
    );

    let mut audited = audited_invocation();
    audited.acknowledgement.sequence = 0;
    assert!(
        ConnectionAuditEvidence::new(AuditSource(audited))
            .acknowledgement(invocation_query())
            .await
            .is_err()
    );

    let mut audited = audited_invocation();
    audited.fact.permit_ref = MessageField::none();
    assert!(
        ConnectionAuditEvidence::new(AuditSource(audited))
            .acknowledgement(invocation_query())
            .await
            .is_err()
    );
}

#[derive(Clone)]
struct GrantSource(ConnectionGrantRecord);

impl ConnectionGrantStateSource for GrantSource {
    async fn grant_state(
        &self,
        _reference: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionGrantRef,
    ) -> Result<ConnectionGrantRecord, AdmissionError> {
        Ok(self.0.clone())
    }
}

fn grant_record_from(state: &super::tests::FakeState) -> ConnectionGrantRecord {
    let grant = state.grant.clone();
    ConnectionGrantRecord {
        grant_ref: grant.grant_ref.clone(),
        grant: ConnectionGrant {
            grant_id: grant.grant_ref.grant_id.clone(),
            terms: MessageField::some(grant.terms),
            lifecycle: grant.lifecycle.into(),
            resource_parent: grant.grant_ref.resource_parent.clone(),
            ..Default::default()
        },
        stream_revision: grant.stream_revision,
    }
}

fn grant_record() -> ConnectionGrantRecord {
    grant_record_from(&fixture())
}

#[tokio::test]
async fn a_grant_state_is_observed_at_its_exact_identity() {
    let state = fixture();
    let expected = state.grant.clone();
    let observed = ConnectionGrantHistory::new(GrantSource(grant_record_from(&state)))
        .grant(&grant_ref())
        .await
        .unwrap();
    assert_eq!(observed, expected);
}

#[tokio::test]
async fn a_grant_state_for_another_stream_is_refused() {
    let mut record = grant_record();
    record.grant.resource_parent = MessageField::some(project("other-project"));
    assert!(
        ConnectionGrantHistory::new(GrantSource(record))
            .grant(&grant_ref())
            .await
            .is_err()
    );

    let mut record = grant_record();
    record.grant.terms = MessageField::none();
    assert!(
        ConnectionGrantHistory::new(GrantSource(record))
            .grant(&grant_ref())
            .await
            .is_err()
    );
}

#[derive(Clone)]
struct PermitSource(ConnectionPermissionRecord);

impl ConnectionPermissionStateSource for PermitSource {
    async fn permission(&self, _reference: &PolicyRuleRef) -> Result<ConnectionPermissionRecord, AdmissionError> {
        Ok(self.0.clone())
    }
}

fn permission_record() -> ConnectionPermissionRecord {
    let permit = fixture().permit;
    ConnectionPermissionRecord {
        policy_ref: permit.policy_ref.clone(),
        permission: InitializedConnectionPermission {
            subject: permit.policy_ref.subject.clone(),
            policy: MessageField::some(permit.policy),
            resource_parent: MessageField::some(ConnectionPermissionParent {
                subject: permit.policy_ref.subject.clone(),
            }),
            ..Default::default()
        },
        stream_revision: 1,
    }
}

#[tokio::test]
async fn a_permission_history_is_observed_with_every_permit() {
    let expected = fixture().permit;
    let observed = ConnectionPermissionHistory::new(PermitSource(permission_record()))
        .permit(&permit_ref())
        .await
        .unwrap();
    assert_eq!(observed, expected);
}

#[tokio::test]
async fn a_grant_observes_the_current_revision_of_its_permit_history() {
    let admitted = permit_ref();
    let mut record = permission_record();
    record.stream_revision += 1;
    record.policy_ref.stream_revision = record.stream_revision;
    let current = record.policy_ref.clone();
    let observed = ConnectionPermissionHistory::new(PermitSource(record))
        .permit(&admitted)
        .await
        .unwrap();
    assert_eq!(observed.policy_ref, current);
    assert_eq!(observed.policy, fixture().permit.policy);
}

#[tokio::test]
async fn a_cleared_permission_history_is_withdrawn() {
    let mut record = permission_record();
    record.permission.policy = MessageField::none();
    record.stream_revision += 1;
    record.policy_ref.stream_revision = record.stream_revision;
    assert_eq!(
        ConnectionPermissionHistory::new(PermitSource(record))
            .permit(&permit_ref())
            .await
            .err(),
        Some(AdmissionError::Denied("permit cleared"))
    );
}

#[tokio::test]
async fn a_successor_permission_revision_is_observed_but_an_older_one_is_not() {
    let mut successor = permission_record();
    successor.policy_ref.stream_revision = 2;
    successor.stream_revision = 2;
    let observed = ConnectionPermissionHistory::new(PermitSource(successor))
        .permit(&permit_ref())
        .await
        .unwrap();
    assert_eq!(observed.policy_ref.stream_revision, 2);

    let mut stale = permission_record();
    stale.policy_ref.stream_revision = 1;
    stale.stream_revision = 1;
    let mut reference = permit_ref();
    reference.stream_revision = 2;
    assert!(
        ConnectionPermissionHistory::new(PermitSource(stale))
            .permit(&reference)
            .await
            .is_err()
    );
}

#[derive(Clone)]
struct EgressSource(EgressPolicyRecord);

impl EgressPolicyRecordSource for EgressSource {
    async fn effective(&self, _query: EgressQuery) -> Result<EgressPolicyRecord, AdmissionError> {
        Ok(self.0.clone())
    }
}

fn egress_record() -> EgressPolicyRecord {
    let egress = fixture().egress;
    EgressPolicyRecord {
        scope: egress.scope,
        policy_ref: egress.policy_ref,
        policy: egress.policy,
    }
}

#[tokio::test]
async fn an_effective_egress_evaluation_is_bound_to_its_scope() {
    let expected = fixture().egress;
    let query = EgressQuery {
        tenant_id: node("tenant-node"),
        grant: fixture().grant.terms,
        connection_ref: connection_ref(),
        destination: destination(),
    };
    let observed = ScopedEgressPolicy::new(EgressSource(egress_record()))
        .effective_egress(query)
        .await
        .unwrap();
    assert_eq!(observed, expected);
}

#[tokio::test]
async fn an_egress_evaluation_for_another_session_or_connection_is_refused() {
    let query = EgressQuery {
        tenant_id: node("tenant-node"),
        grant: fixture().grant.terms,
        connection_ref: connection_ref(),
        destination: destination(),
    };

    let mut record = egress_record();
    record.scope.holder = EgressHolder::Session(trogonai_session_references_proto::sessions::v1alpha1::SessionId {
        value: "other-session".to_owned(),
    });
    assert!(
        ScopedEgressPolicy::new(EgressSource(record))
            .effective_egress(query.clone())
            .await
            .is_err()
    );

    let mut record = egress_record();
    record.scope.tenant_id = node("other-tenant");
    assert!(
        ScopedEgressPolicy::new(EgressSource(record))
            .effective_egress(query.clone())
            .await
            .is_err()
    );

    let mut record = egress_record();
    record.policy = EgressPermissionPolicy::default();
    assert!(
        ScopedEgressPolicy::new(EgressSource(record))
            .effective_egress(query)
            .await
            .is_err()
    );
}

#[derive(Clone)]
struct ProjectSource(ProjectStanding);

impl ProjectStandingSource for ProjectSource {
    async fn project_standing(&self, _query: &OwnerQuery) -> Result<ProjectStanding, AdmissionError> {
        Ok(self.0)
    }
}

#[derive(Clone)]
struct ClaimSource(Result<AccountClaimObservation, AdmissionError>);

impl AccountClaimSource for ClaimSource {
    async fn claim(&self, _query: AccountClaimQuery) -> Result<AccountClaimObservation, AdmissionError> {
        self.0.clone()
    }
}

#[derive(Clone)]
struct OwnerSource(OwnerStanding);

impl OwnerStandingSource for OwnerSource {
    async fn owner(&self, _query: OwnerQuery) -> Result<OwnerStanding, AdmissionError> {
        Ok(self.0.clone())
    }
}

fn owner_query() -> OwnerQuery {
    let connection = connection_ref();
    OwnerQuery {
        tenant_id: node("tenant-node"),
        connection_ref: connection.clone(),
        owner: fixture().standing.connection.owner,
        provider_account: Some(ProviderAccount {
            fingerprint: MessageField::some(ProviderAccountFingerprint {
                value: vec![4; 32],
                generation: 1,
            }),
            ..Default::default()
        }),
        account_claim_id: Some(ProviderAccountClaimId {
            value: "g1_claim".to_owned(),
        }),
    }
}

fn claim_observation() -> AccountClaimObservation {
    let query = owner_query();
    AccountClaimObservation {
        claim_id: query.account_claim_id.clone().unwrap(),
        fingerprint: query
            .provider_account
            .as_ref()
            .unwrap()
            .fingerprint
            .as_option()
            .cloned()
            .unwrap(),
        lifecycle: ProviderAccountClaimLifecycle::Bound,
        holder: query.connection_ref.connection_id.as_option().cloned(),
        resource_parent: query.connection_ref.resource_parent.as_option().cloned().unwrap(),
        stream_revision: 1,
    }
}

fn owner_standing(claims: ClaimSource) -> AccountBoundStanding<ProjectSource, ClaimSource> {
    AccountBoundStanding::new(
        ProjectSource(ProjectStanding {
            project_active: true,
            owner_access: true,
        }),
        claims,
    )
}

#[tokio::test]
async fn a_bound_account_claim_completes_owner_standing() {
    let standing = owner_standing(ClaimSource(Ok(claim_observation())))
        .owner(owner_query())
        .await
        .unwrap();
    assert_eq!(
        standing,
        OwnerStanding {
            project_active: true,
            owner_access: true,
            account_bound: true,
        }
    );
}

#[tokio::test]
async fn a_released_or_foreign_claim_withdraws_account_binding() {
    let mut released = claim_observation();
    released.lifecycle = ProviderAccountClaimLifecycle::Released;
    assert!(
        owner_standing(ClaimSource(Ok(released)))
            .owner(owner_query())
            .await
            .is_err()
    );

    let mut foreign = claim_observation();
    foreign.holder = Some(ConnectionId {
        value: "other-connection".to_owned(),
    });
    assert!(
        owner_standing(ClaimSource(Ok(foreign)))
            .owner(owner_query())
            .await
            .is_err()
    );

    let mut other_account = claim_observation();
    other_account.fingerprint.value = vec![5; 32];
    assert!(
        owner_standing(ClaimSource(Ok(other_account)))
            .owner(owner_query())
            .await
            .is_err()
    );

    assert!(
        owner_standing(ClaimSource(Err(AdmissionError::Unavailable)))
            .owner(owner_query())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_account_without_a_provider_account_needs_no_claim() {
    let mut query = owner_query();
    query.provider_account = None;
    query.account_claim_id = None;
    let standing = owner_standing(ClaimSource(Err(AdmissionError::Unavailable)))
        .owner(query)
        .await
        .unwrap();
    assert!(standing.account_bound);

    let mut query = owner_query();
    query.provider_account = None;
    assert!(
        owner_standing(ClaimSource(Err(AdmissionError::Unavailable)))
            .owner(query)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn executor_expiry_withdraws_admission_and_status() {
    let facts = super::tests::FakeFacts::new(fixture());
    let admission = super::tests::test_admission(&facts);
    let context = context();
    let request = request();

    let admitted = admission.admit(&context, &request).await.unwrap();
    facts.update(|state| {
        state.executor.expires_at = Some(SystemTime::now() - Duration::from_secs(1));
    });
    assert!(admission.admit(&context, &request).await.is_err());
    assert!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );

    let status = AdmissionContext::for_status(caller(), context.acquisition_ref().clone());
    assert!(admission.authorize_status(&status).await.is_err());
}

#[tokio::test]
async fn a_permit_policy_admits_when_any_permit_matches() {
    let facts = super::tests::FakeFacts::new(fixture());
    let admission = super::tests::test_admission(&facts);
    let context = context();
    let request = request();

    let mut other = facts.state.lock().unwrap().permit.policy.permitted[0].clone();
    other.target = MessageField::some(
        trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionTarget {
            target: Some(
                trogonai_policy_proto::connection_permissions::v1alpha1::connection_target::Target::ConnectionId(
                    Box::new(ConnectionId {
                        value: "other-connection".to_owned(),
                    }),
                ),
            ),
        },
    );
    facts.update(|state| state.permit.policy.permitted.insert(0, other));
    admission.admit(&context, &request).await.unwrap();

    facts.update(|state| {
        state.permit.policy.permitted.remove(1);
    });
    assert!(admission.admit(&context, &request).await.is_err());
}

#[tokio::test]
async fn grant_and_invocation_withdrawal_are_denied() {
    let facts = super::tests::FakeFacts::new(fixture());
    let admission = super::tests::test_admission(&facts);
    let context = context();
    let request = request();
    let admitted = admission.admit(&context, &request).await.unwrap();

    facts.update(|state| state.grant.lifecycle = ConnectionGrantLifecycle::Revoked);
    assert!(admission.admit(&context, &request).await.is_err());
    assert!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );

    let facts = super::tests::FakeFacts::new(fixture());
    let admission = super::tests::test_admission(&facts);
    let admitted = admission.admit(&context, &request).await.unwrap();
    facts.update(|state| state.invocation.kind = InvocationFactKind::Completed);
    assert!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_owner_source_cannot_assert_account_binding_without_the_claim() {
    let owners = OwnerSource(OwnerStanding {
        project_active: true,
        owner_access: true,
        account_bound: true,
    });
    let mut released = claim_observation();
    released.lifecycle = ProviderAccountClaimLifecycle::Released;
    assert!(
        AccountBoundOwner::new(owners.clone(), ClaimSource(Ok(released)))
            .owner(owner_query())
            .await
            .is_err()
    );

    let owners = OwnerSource(OwnerStanding {
        project_active: true,
        owner_access: true,
        account_bound: false,
    });
    let standing = AccountBoundOwner::new(owners, ClaimSource(Ok(claim_observation())))
        .owner(owner_query())
        .await
        .unwrap();
    assert!(!standing.account_bound);
}

#[tokio::test]
async fn egress_scope_changes_are_stale_after_admission() {
    let facts = super::tests::FakeFacts::new(fixture());
    let admission = super::tests::test_admission(&facts);
    let context = context();
    let request = request();
    let admitted = admission.admit(&context, &request).await.unwrap();

    facts.update(|state| {
        state.egress.scope.holder =
            EgressHolder::Session(trogonai_session_references_proto::sessions::v1alpha1::SessionId {
                value: "other-session".to_owned(),
            })
    });
    assert!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );
}

#[cfg(feature = "connector-authority")]
#[tokio::test]
async fn gateway_audit_evidence_is_bound_to_the_attested_principal() {
    let state = super::tests::gateway_tests::gateway_fixture();
    let mut audited = audited_invocation_from(&state);
    let accepted = ConnectionAuditEvidence::new(AuditSource(audited.clone()))
        .acknowledgement(invocation_query())
        .await
        .unwrap();
    assert_eq!(accepted, state.invocation);
    audited.fact.principal.get_or_insert_default().value = "other".into();
    assert!(
        ConnectionAuditEvidence::new(AuditSource(audited))
            .acknowledgement(invocation_query())
            .await
            .is_err()
    );
}
