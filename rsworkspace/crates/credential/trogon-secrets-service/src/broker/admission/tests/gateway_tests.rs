use buffa::MessageName as _;
use trogon_decider::{EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, evaluate_decision};
use trogonai_connection_audit_proto::audit::v1alpha1::DelegatedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    HttpMethod, HttpRequestRestrictions, HttpRequestRule, PersonOwner, PrincipalId, ProviderSubjectKind,
    provider_app_parent,
};
use trogonai_connections_proto::catalog::v1alpha1::{CredentialInjection, credential_injection};
use trogonai_connections_proto::grants::v1alpha1::WorkloadHolder;
use trogonai_credential_broker_proto::v1alpha1::{AcquisitionAccepted, ModelAcquisitionAccepted, acquisition_event};
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_policy_proto::connection_permissions::v1alpha1::WorkloadPurpose;

use super::*;
use crate::broker::{AcquisitionState, acquisition::AcceptAcquisition, codec::AcquisitionEvent};

pub(crate) fn gateway_fixture() -> FakeState {
    let mut state = fixture();
    let principal = WorkloadPrincipal {
        spiffe_id: "spiffe://trogon.example/tenant-node/llm-gateway".to_owned(),
        tenant: state.invocation.tenant_id.value.clone(),
        project: PROJECT.to_owned(),
        role: WorkloadRole::LlmGateway.into(),
        application_id: None,
    };
    let holder = WorkloadHolder {
        principal: MessageField::some(principal.clone()),
        purpose: WorkloadPurpose::ModelInference.into(),
        provider_account: MessageField::none(),
    };
    let owner = PrincipalId {
        value: "owner-1".to_owned(),
    };
    let subject = PolicySubject {
        subject: Some(policy_subject::Subject::Workload(principal.role)),
    };
    let restrictions = HttpRequestRestrictions {
        rules: ["/v1/messages", "/v1/messages/count_tokens"]
            .into_iter()
            .map(|path| HttpRequestRule {
                host: MessageField::some(destination()),
                methods: vec![HttpMethod::Post.into()],
                path_prefix: path.to_owned(),
            })
            .collect(),
    };

    let mut connection = connection_ref();
    connection.resource_parent = MessageField::some(project(PROJECT));
    state.standing.connection.connection_ref = connection.clone();
    let mut app = state.standing.connection.provider_app_ref.clone().unwrap();
    app.resource_parent.get_or_insert_default().scope =
        Some(provider_app_parent::Scope::Project(Box::new(project(PROJECT))));
    state.standing.connection.configuration.provider_app_ref = MessageField::some(app.clone());
    state.standing.connection.provider_app_ref = Some(app.clone());
    state.standing.app.as_mut().unwrap().app_ref = app;
    let auth = &mut state.standing.connection.authorization;
    auth.attempt_id.get_or_insert_default().value = "attempt-1".into();
    let account = auth.provider_account.get_or_insert_default();
    account.subject_kind = ProviderSubjectKind::User.into();
    let fingerprint = account.fingerprint.get_or_insert_default();
    fingerprint.value = vec![4; 32];
    fingerprint.generation = 1;
    auth.account_claim_id.get_or_insert_default().value = "g1_claim".into();
    auth.bindings[0].secret_ref.get_or_insert_default().id = "oauth-binding-1".into();
    state.standing.connection.owner.owner = Some(connection_owner::Owner::Person(Box::new(PersonOwner {
        principal_id: MessageField::some(owner.clone()),
    })));
    let proxy = state.standing.release.definition.proxy.get_or_insert_default();
    proxy.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    proxy.restrictions = MessageField::some(restrictions.clone());
    proxy.credential_injections = vec![CredentialInjection {
        role: MessageField::some(role("access")),
        placement: Some(credential_injection::Placement::Bearer(Box::default())),
    }];

    state.permit.policy_ref.subject = MessageField::some(subject.clone());
    let permit = &mut state.permit.policy.permitted[0];
    permit.target.get_or_insert_default().target = Some(connection_target::Target::ConnectionId(Box::new(
        connection.connection_id.as_option().unwrap().clone(),
    )));
    permit.modes = vec![ConnectionUseMode::HttpProxy.into()];
    permit.workload_purposes = vec![WorkloadPurpose::ModelInference.into()];
    permit.ceiling.get_or_insert_default().http_requests = MessageField::some(restrictions.clone());

    state.invocation.connection_ref = connection.clone();
    state.invocation.authorized_use =
        InvocationUse::Workload(workload::audited_use(&holder, &grant_ref(), &state.invocation.tenant_id).unwrap());
    state.invocation.permit_ref = state.permit.policy_ref.clone();
    state.invocation.delegation = Some(DelegatedUse {
        owner: MessageField::some(owner),
        delegating_permit_ref: MessageField::some(state.permit.policy_ref.clone()),
    });
    let terms = &mut state.grant.terms;
    terms.holder = Some(connection_grant_terms::Holder::Workload(Box::new(holder)));
    terms.connection_ref = MessageField::some(connection.clone());
    terms.admitting_permit_ref = MessageField::some(state.permit.policy_ref.clone());
    terms.proxy_binding.get_or_insert_default().transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    terms.authority_ceiling.get_or_insert_default().http_requests = MessageField::some(restrictions);
    state.egress.scope.connection_ref = connection;
    state.egress.scope.holder = EgressHolder::Workload(principal);
    state.egress.policy_ref.subject = MessageField::some(subject);
    state
}

#[tokio::test]
async fn session_and_model_genesis_preserve_distinct_wire_types_and_replay_evidence() {
    for (state, expected) in [
        (fixture(), AcquisitionAccepted::FULL_NAME),
        (gateway_fixture(), ModelAcquisitionAccepted::FULL_NAME),
    ] {
        let facts = FakeFacts::new(state);
        let admission = test_admission(&facts);
        let context = context();
        let admitted = admission.admit(&context, &request()).await.unwrap();
        let mut command = AcceptAcquisition {
            stream_id: "acquisition".into(),
            acquisition_ref: context.acquisition_ref().clone(),
            acceptance: admitted.acceptance,
        };
        let (decided, events) = evaluate_decision(AcquisitionState::default(), &command).unwrap();
        let event = events.first();
        assert_eq!(event.event_type().unwrap(), expected);
        let bytes = event.encode().unwrap();
        let EventDecodeOutcome::Decoded(decoded) = AcquisitionEvent::decode(EventData::new(expected, &bytes)).unwrap()
        else {
            panic!("missing broker genesis");
        };
        let replayed = AcquisitionState::default().evolve(&decoded).unwrap();
        assert_eq!(decided, replayed);
        assert_eq!(
            replayed.present().unwrap().acceptance.as_option(),
            Some(&command.acceptance)
        );

        command.acceptance.granted_use = MessageField::some(GrantedUse::default());
        command.acceptance.workload_use = MessageField::some(Default::default());
        assert!(evaluate_decision(AcquisitionState::default(), &command).is_err());
        command.acceptance.granted_use = MessageField::none();
        command.acceptance.workload_use = MessageField::none();
        assert!(evaluate_decision(AcquisitionState::default(), &command).is_err());
    }
}

#[tokio::test]
async fn personal_gateway_admission_replays_without_session_and_rechecks_the_live_permit() {
    let facts = FakeFacts::new(gateway_fixture());
    let admission = test_admission(&facts);
    let context = context();
    let admitted = admission.admit(&context, &request()).await.unwrap();
    assert!(admitted.acceptance.granted_use.is_unset());
    assert!(admitted.acceptance.workload_use.is_set());
    assert!(admitted.acceptance.delegated_use.is_set());
    let replay = |acceptance| {
        AcquisitionState::default().evolve(&AcquisitionEvent::from_event(acquisition_event::Event::ModelAccepted(
            Box::new(ModelAcquisitionAccepted {
                acquisition_ref: MessageField::some(context.acquisition_ref().clone()),
                acceptance: MessageField::some(acceptance),
            }),
        )))
    };
    assert!(replay(admitted.acceptance.clone()).is_ok());
    let mut ambiguous = admitted.acceptance.clone();
    ambiguous.granted_use = MessageField::some(GrantedUse::default());
    assert!(replay(ambiguous).is_err());
    let mut foreign = admitted.acceptance.clone();
    foreign
        .workload_use
        .get_or_insert_default()
        .principal
        .get_or_insert_default()
        .project = "foreign".into();
    assert!(replay(foreign).is_err());
    admission
        .reauthorize(&context, &admitted.lease, &admitted.acceptance)
        .await
        .unwrap();
    facts.update(|state| state.permit.policy.permitted.clear());
    assert!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn gateway_reauthorization_detects_a_changed_oauth_account() {
    let facts = FakeFacts::new(gateway_fixture());
    let admission = test_admission(&facts);
    let context = context();
    let admitted = admission.admit(&context, &request()).await.unwrap();
    facts.update(|state| {
        let auth = &mut state.standing.connection.authorization;
        auth.provider_account
            .get_or_insert_default()
            .fingerprint
            .get_or_insert_default()
            .value = vec![8; 32];
        auth.account_claim_id.get_or_insert_default().value = "g1_other".into();
    });
    assert_eq!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await,
        Err(AdmissionError::Stale),
    );
}

#[tokio::test]
async fn gateway_cannot_borrow_other_authority_or_widen_its_profile() {
    async fn denied(change: impl FnOnce(&mut FakeState)) {
        let mut state = gateway_fixture();
        change(&mut state);
        let facts = FakeFacts::new(state);
        assert!(test_admission(&facts).admit(&context(), &request()).await.is_err());
    }
    denied(|s| s.invocation.authorized_use = fixture().invocation.authorized_use).await;
    denied(|s| s.invocation.delegation = None).await;
    denied(|s| {
        s.invocation
            .delegation
            .as_mut()
            .unwrap()
            .owner
            .get_or_insert_default()
            .value = "other".into()
    })
    .await;
    denied(|s| s.standing.connection.owner = fixture().standing.connection.owner).await;
    denied(|s| s.standing.connection.lifecycle = ConnectionLifecycle::Unspecified).await;
    denied(|s| s.standing.connection.authorization.authorization_generation += 1).await;
    denied(|s| s.standing.connection.authorization.bindings.clear()).await;
    denied(|s| s.standing.connection.authorization.bindings[0].borrowed = true).await;
    denied(|s| s.standing.connection.authorization.bindings[0].secret_ref = MessageField::none()).await;
    denied(|s| s.standing.connection.authorization.attempt_id = MessageField::none()).await;
    denied(|s| s.standing.connection.authorization.provider_account = MessageField::none()).await;
    denied(|s| s.standing.connection.authorization.account_claim_id = MessageField::none()).await;
    denied(|s| s.standing.owner.account_bound = false).await;
    denied(|s| {
        s.standing
            .connection
            .authorization
            .provider_account
            .get_or_insert_default()
            .subject_kind = ProviderSubjectKind::Unspecified.into()
    })
    .await;
    denied(|s| {
        s.standing
            .connection
            .authorization
            .provider_account
            .get_or_insert_default()
            .fingerprint
            .get_or_insert_default()
            .generation = 0
    })
    .await;
    denied(|s| {
        s.standing
            .connection
            .authorization
            .provider_account
            .get_or_insert_default()
            .fingerprint
            .get_or_insert_default()
            .value
            .truncate(31)
    })
    .await;
    denied(|s| {
        if let Some(connection_grant_terms::Holder::Workload(holder)) = &mut s.grant.terms.holder {
            holder.provider_account = MessageField::some(Default::default());
        }
    })
    .await;
    denied(|s| {
        s.standing
            .release
            .definition
            .proxy
            .get_or_insert_default()
            .credential_injections
            .clear()
    })
    .await;
    denied(|s| s.standing.release.definition.proxy.get_or_insert_default().restrictions = MessageField::none()).await;
    denied(|s| {
        s.grant.terms.proxy_binding.get_or_insert_default().transport_profile =
            HttpTransportProfile::FiniteBufferedHttpsV1.into()
    })
    .await;
    denied(|s| {
        s.grant
            .terms
            .authority_ceiling
            .get_or_insert_default()
            .http_requests
            .get_or_insert_default()
            .rules[0]
            .path_prefix = "/".into()
    })
    .await;
    denied(|s| s.permit.policy.permitted[0].workload_purposes = vec![WorkloadPurpose::FileImport.into()]).await;
    denied(|s| s.permit.policy.permitted[0].modes.clear()).await;
    denied(|s| s.permit.policy.permitted[0].target = fixture().permit.policy.permitted[0].target.clone()).await;
    denied(|s| s.egress.policy_ref = fixture().egress.policy_ref).await;
    denied(|s| s.egress.scope.holder = fixture().egress.scope.holder).await;
    denied(|s| s.executor.recovery_fence = 0).await;
    for change in [
        (|p: &mut WorkloadPrincipal| p.role = WorkloadRole::Files.into()) as fn(&mut WorkloadPrincipal),
        |p| p.project = "other".into(),
        |p| p.tenant = "other".into(),
        |p| p.spiffe_id = "spiffe://trogon.example/other".into(),
    ] {
        denied(|s| {
            if let Some(connection_grant_terms::Holder::Workload(holder)) = &mut s.grant.terms.holder {
                change(holder.principal.get_or_insert_default());
            }
        })
        .await;
    }
}
