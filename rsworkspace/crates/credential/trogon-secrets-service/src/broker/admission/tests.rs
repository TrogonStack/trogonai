use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::McpBindingId;
use trogonai_secrets_exchange_proto::v1alpha1::McpGrantRef;

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::GrantedUse;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, AuthorityCeiling, ConnectionGrantId, ConnectionGrantRef, ConnectionId, ConnectionOwner,
    ConnectionRef, ConnectionUseMode, ConnectorId, ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef,
    CredentialBinding, CredentialRoleName, Digest, GrantedAuthority, HttpTransportProfile, InvocationId,
    ProjectResourceParent, ProviderAppId, ProviderAppParent, ProviderAppRef, ProviderScope, ProxyBinding,
    ProxyBindingId, ScopeEvidence, connection_owner,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
    EgressDestination, EgressHost, EgressPermissionPolicy, egress_destination,
};
use trogonai_connections_proto::catalog::v1alpha1::{
    ApiDestination, AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, CredentialRoleDefinition,
    CredentialRoleKind, ProxyProfile, api_destination,
};
use trogonai_connections_proto::connections::v1alpha1::{
    Authentication, AuthorizationRecord, ConnectionConfiguration, ConnectionLifecycle, authentication,
};
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantAudience, ConnectionGrantLifecycle, ConnectionGrantTerms, SessionAttemptHolder,
    connection_grant_terms,
};
use trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquireCredentialRequest, AcquisitionPurpose, ConnectorCredentialUse, acquisition_purpose, connector_credential_use,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::v1alpha1::{
    ConnectionCeiling, ConnectionPermissionPolicy, ConnectionPermit, ConnectionTarget, ConnectionsUnder,
    connection_target,
};
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

use super::*;
use crate::broker::ports::BrokerAdmission;
use crate::fixtures::{RUNTIME_SERVICE, tenant};

#[cfg(feature = "connector-authority")]
pub(crate) mod gateway_tests;

pub(crate) const PROJECT: &str = "execution";
pub(crate) const CUSTODY: &str = "custody";
pub(crate) const GRANT: &str = "grant-1";
pub(crate) const INVOCATION: &str = "invocation-1";
pub(crate) const CORRELATION: &str = "audit-1";
pub(crate) const BINDING: &str = "binding-1";

#[derive(Clone)]
pub(crate) struct FakeFacts {
    pub(crate) state: Arc<Mutex<FakeState>>,
}

pub(crate) struct FakeState {
    pub(crate) invocation: InvocationEvidence,
    pub(crate) executor: ExecutorRegistration,
    pub(crate) grant: GrantObservation,
    pub(crate) permit: PermitObservation,
    pub(crate) egress: EgressObservation,
    pub(crate) standing: ConnectionStanding,
}

impl FakeFacts {
    pub(crate) fn new(state: FakeState) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
        }
    }

    pub(crate) fn update(&self, update: impl FnOnce(&mut FakeState)) {
        update(&mut self.state.lock().unwrap());
    }
}

impl InvocationEvidenceSource for FakeFacts {
    async fn acknowledgement(&self, _query: InvocationQuery) -> Result<InvocationEvidence, AdmissionError> {
        Ok(self.state.lock().unwrap().invocation.clone())
    }
}

impl ExecutorRegistry for FakeFacts {
    async fn registration(&self, _caller: &crate::ReleaseCaller) -> Result<ExecutorRegistration, AdmissionError> {
        Ok(self.state.lock().unwrap().executor.clone())
    }
}

impl GrantHistory for FakeFacts {
    async fn grant(&self, _reference: &ConnectionGrantRef) -> Result<GrantObservation, AdmissionError> {
        Ok(self.state.lock().unwrap().grant.clone())
    }
}

impl PermitHistory for FakeFacts {
    async fn permit(&self, _reference: &PolicyRuleRef) -> Result<PermitObservation, AdmissionError> {
        Ok(self.state.lock().unwrap().permit.clone())
    }
}

impl EgressPolicySource for FakeFacts {
    async fn effective_egress(&self, _query: EgressQuery) -> Result<EgressObservation, AdmissionError> {
        Ok(self.state.lock().unwrap().egress.clone())
    }
}

impl ConnectionStandingSource for FakeFacts {
    async fn standing(
        &self,
        _tenant_id: &NodeId,
        _reference: &ConnectionRef,
    ) -> Result<ConnectionStanding, AdmissionError> {
        Ok(self.state.lock().unwrap().standing.clone())
    }
}

pub(crate) type TestAdmission = NativeAdmission<FakeFacts, FakeFacts, FakeFacts, FakeFacts, FakeFacts, FakeFacts>;

pub(crate) fn test_admission(facts: &FakeFacts) -> TestAdmission {
    NativeAdmission::new(
        facts.clone(),
        facts.clone(),
        facts.clone(),
        facts.clone(),
        facts.clone(),
        facts.clone(),
    )
}

pub(crate) fn node(value: &str) -> NodeId {
    NodeId {
        value: value.to_owned(),
    }
}

pub(crate) fn project(value: &str) -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: value.to_owned(),
        }),
    }
}

pub(crate) fn digest(byte: u8) -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: vec![byte; 32],
    }
}

pub(crate) fn timestamp(time: SystemTime) -> Timestamp {
    let duration = time.duration_since(UNIX_EPOCH).unwrap();
    Timestamp {
        seconds: duration.as_secs() as i64,
        nanos: duration.subsec_nanos() as i32,
        ..Default::default()
    }
}

pub(crate) fn scope(value: &str) -> ProviderScope {
    ProviderScope {
        value: value.to_owned(),
    }
}

pub(crate) fn role(value: &str) -> CredentialRoleName {
    CredentialRoleName {
        value: value.to_owned(),
    }
}

pub(crate) fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: GRANT.to_owned(),
        }),
        resource_parent: MessageField::some(project(PROJECT)),
    }
}

pub(crate) fn connection_ref() -> ConnectionRef {
    ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration_digest: MessageField::some(digest(3)),
        connector_release_ref: MessageField::some(ConnectorReleaseRef {
            release_id: MessageField::some(ConnectorReleaseId {
                value: "release-1".to_owned(),
            }),
            definition_digest: MessageField::some(digest(4)),
            resource_parent: MessageField::some(ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: "linear".to_owned(),
                }),
            }),
        }),
        resource_parent: MessageField::some(project(CUSTODY)),
    }
}

fn app_ref() -> ProviderAppRef {
    ProviderAppRef {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app-1".to_owned(),
        }),
        resource_parent: MessageField::some(ProviderAppParent {
            scope: Some(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::provider_app_parent::Scope::Project(Box::new(project(
                    CUSTODY,
                ))),
            ),
        }),
    }
}

pub(crate) fn destination() -> EgressHost {
    EgressHost {
        host: "api.linear.app".to_owned(),
        port: 443,
    }
}

pub(crate) fn permit_ref() -> PolicyRuleRef {
    PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: MessageField::some(PolicySubject {
            subject: Some(policy_subject::Subject::Node(Box::new(node("node-execution")))),
        }),
        stream_revision: 1,
    }
}

pub(crate) fn request() -> AcquireCredentialRequest {
    AcquireCredentialRequest {
        r#use: MessageField::some(ConnectorCredentialUse {
            binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProxyBindingRef {
                    grant_ref: MessageField::some(grant_ref()),
                    binding_id: MessageField::some(ProxyBindingId {
                        value: BINDING.to_owned(),
                    }),
                },
            ))),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: INVOCATION.to_owned(),
        }),
        correlation_id: MessageField::some(AuditCorrelationId {
            value: CORRELATION.to_owned(),
        }),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
    }
}

fn acquisition_ref(tenant_id: NodeId) -> trogonai_credential_broker_proto::v1alpha1::AcquisitionRef {
    trogonai_credential_broker_proto::v1alpha1::AcquisitionRef {
        tenant_id: MessageField::some(tenant_id),
        resource_parent: MessageField::some(project(PROJECT)),
        acquisition_id: MessageField::some(trogonai_credential_broker_proto::v1alpha1::AcquisitionId {
            sha256: vec![7; 32],
        }),
    }
}

pub(crate) fn caller() -> crate::ReleaseCaller {
    let tenant = tenant();
    crate::ReleaseCaller::from_route_tokens(tenant.as_str(), "service", RUNTIME_SERVICE).unwrap()
}

pub(crate) fn context() -> AdmissionContext {
    AdmissionContext::new(caller(), acquisition_ref(node("tenant-node")), digest(8))
}

pub(crate) fn fixture() -> FakeState {
    let now = SystemTime::now();
    let connection = connection_ref();
    let app = app_ref();
    let destination = destination();
    let role = role("access");
    let proxy_binding = ProxyBinding {
        binding_id: MessageField::some(ProxyBindingId {
            value: BINDING.to_owned(),
        }),
        relay_origin: "https://relay.example".to_owned(),
        upstream: MessageField::some(destination.clone()),
        credential_role: MessageField::some(role.clone()),
        api_destination_id: MessageField::some(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ApiDestinationId {
                value: "linear-api".to_owned(),
            },
        ),
        transport_profile: HttpTransportProfile::FiniteBufferedHttpsV1.into(),
    };
    let grant = GrantObservation {
        grant_ref: grant_ref(),
        terms: ConnectionGrantTerms {
            connection_ref: MessageField::some(connection.clone()),
            authorization_generation: 1,
            authority_ceiling: MessageField::some(AuthorityCeiling {
                scopes: vec![scope("read")],
                ..Default::default()
            }),
            mode: ConnectionUseMode::HttpProxy.into(),
            confirmation_key_thumbprint: MessageField::some(digest(6)),
            audience: ConnectionGrantAudience::HttpProxy.into(),
            admitting_permit_ref: MessageField::some(permit_ref()),
            expires_at: MessageField::some(timestamp(now + Duration::from_secs(300))),
            proxy_binding: MessageField::some(proxy_binding),
            mcp_binding: MessageField::none(),
            resource_parent: MessageField::some(project(PROJECT)),
            holder: Some(connection_grant_terms::Holder::SessionAttempt(Box::new(
                SessionAttemptHolder {
                    session_id: MessageField::some(SessionId {
                        value: "session-1".to_owned(),
                    }),
                    execution_attempt_id: "attempt-1".to_owned(),
                    agent_revision_ref: MessageField::default(),
                    plan_digest: MessageField::some(digest(5)),
                },
            ))),
        },
        lifecycle: ConnectionGrantLifecycle::Activated,
        stream_revision: 1,
    };
    let invocation = InvocationEvidence {
        kind: InvocationFactKind::Accepted,
        acknowledgement: InvocationAcknowledgement {
            event_id: "event-1".to_owned(),
            stream: "audit-stream".to_owned(),
            sequence: 1,
            invocation_id: InvocationId {
                value: INVOCATION.to_owned(),
            },
            correlation_id: AuditCorrelationId {
                value: CORRELATION.to_owned(),
            },
        },
        tenant_id: node("tenant-node"),
        invocation_id: InvocationId {
            value: INVOCATION.to_owned(),
        },
        correlation_id: AuditCorrelationId {
            value: CORRELATION.to_owned(),
        },
        accepted_at: now,
        authorized_use: InvocationUse::Session(GrantedUse {
            session_id: MessageField::some(SessionId {
                value: "session-1".to_owned(),
            }),
            execution_attempt_id: "attempt-1".to_owned(),
            plan_digest: MessageField::some(digest(5)),
            grant_ref: MessageField::some(grant_ref()),
        }),
        connection_ref: connection.clone(),
        mode: ConnectionUseMode::HttpProxy,
        authorization_generation: 1,
        permit_ref: permit_ref(),
        delegation: None,
        proxy_binding_id: Some(ProxyBindingId {
            value: BINDING.to_owned(),
        }),
        mcp_binding_id: None,
    };
    let executor = ExecutorRegistration {
        tenant_id: node("tenant-node"),
        principal_id: trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId {
            value: RUNTIME_SERVICE.to_owned(),
        },
        registration_revision: 1,
        recovery_fence: 1,
        reply_key_sha256: vec![9; 32],
        project_scope: Vec::new(),
        expires_at: Some(now + Duration::from_secs(300)),
    };
    let release_definition = ConnectorDefinition {
        authentication_methods: vec![AuthenticationMethod::OauthAuthorizationCode.into()],
        credential_roles: vec![CredentialRoleDefinition {
            role: MessageField::some(role.clone()),
            kind: CredentialRoleKind::OauthTokenSet.into(),
            authentication_method: AuthenticationMethod::OauthAuthorizationCode.into(),
        }],
        egress_hosts: vec![destination.clone()],
        proxy: MessageField::some(ProxyProfile {
            api_destinations: vec![ApiDestination {
                id: MessageField::some(
                    trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ApiDestinationId {
                        value: "linear-api".to_owned(),
                    },
                ),
                upstream: MessageField::some(destination.clone()),
                default_for_authentication: true,
                authentication: Some(api_destination::Authentication::CredentialRole(Box::new(role.clone()))),
                file_import_rules: MessageField::none(),
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    let standing = ConnectionStanding {
        connection: ConnectionObservation {
            connection_ref: connection.clone(),
            configuration_digest: digest(3),
            configuration: ConnectionConfiguration {
                contract_version: "1".to_owned(),
                connector_release_ref: connection.connector_release_ref.clone(),
                provider_app_ref: MessageField::some(app.clone()),
                actor_subject_kind:
                    trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderSubjectKind::User
                        .into(),
                requested_scopes: vec![scope("read")],
                authentication: MessageField::some(Authentication {
                    method: Some(authentication::Method::OauthAuthorizationGrant(Box::default())),
                }),
            },
            authorization: AuthorizationRecord {
                granted_authority: MessageField::some(GrantedAuthority {
                    scopes: vec![scope("read")],
                    evidence: ScopeEvidence::ProviderReported.into(),
                    ..Default::default()
                }),
                bindings: vec![CredentialBinding {
                    role: MessageField::some(role.clone()),
                    secret_ref: MessageField::some(Default::default()),
                    binding_generation: 1,
                    borrowed: false,
                }],
                authorization_generation: 1,
                ..Default::default()
            },
            owner: ConnectionOwner {
                owner: Some(connection_owner::Owner::Project(Box::new(
                    trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectOwner {
                        project_id: MessageField::some(ProjectId {
                            value: CUSTODY.to_owned(),
                        }),
                    },
                ))),
            },
            provider_app_ref: Some(app.clone()),
            lifecycle: ConnectionLifecycle::Active,
            mcp_endpoint_origins: Vec::new(),
            acknowledged_egress_hosts: Vec::new(),
            stream_revision: 1,
        },
        release: ReleaseObservation {
            release_ref: connection.connector_release_ref.as_option().cloned().unwrap(),
            standing: ConnectorReleaseStanding::Published,
            definition: release_definition,
            stream_revision: 1,
        },
        app: Some(AppObservation {
            app_ref: app,
            lifecycle: ProviderAppLifecycle::Active,
            stream_revision: 1,
        }),
        owner: OwnerStanding {
            project_active: true,
            owner_access: true,
            account_bound: true,
        },
        linked_grant: None,
    };
    let permit = PermitObservation {
        policy_ref: permit_ref(),
        policy: ConnectionPermissionPolicy {
            permitted: vec![ConnectionPermit {
                target: MessageField::some(ConnectionTarget {
                    target: Some(connection_target::Target::Under(Box::new(ConnectionsUnder {
                        project_id: MessageField::some(ProjectId {
                            value: CUSTODY.to_owned(),
                        }),
                    }))),
                }),
                modes: Vec::new(),
                workload_purposes: Vec::new(),
                ceiling: MessageField::some(ConnectionCeiling {
                    connector_id: MessageField::some(ConnectorId {
                        value: "linear".to_owned(),
                    }),
                    scopes: vec![scope("read")],
                    http_requests: MessageField::some(
                        trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::HttpRequestRestrictions {
                            rules: vec![trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::HttpRequestRule {
                                host: MessageField::some(destination.clone()),
                                methods: vec![trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::HttpMethod::Get.into()],
                                path_prefix: "/".to_owned(),
                            }],
                        },
                    ),
                    ..Default::default()
                }),
            }],
        },
    };
    let egress = EgressObservation {
        policy_ref: PolicyRuleRef {
            kind: PolicyRuleKind::EgressPermission.into(),
            subject: MessageField::some(PolicySubject {
                subject: Some(policy_subject::Subject::Node(Box::new(node("node-execution")))),
            }),
            stream_revision: 1,
        },
        policy: EgressPermissionPolicy {
            permitted: vec![EgressDestination {
                destination: Some(egress_destination::Destination::Host(Box::new(destination))),
            }],
        },
        scope: EgressScope {
            tenant_id: node("tenant-node"),
            holder: EgressHolder::Session(SessionId {
                value: "session-1".to_owned(),
            }),
            connection_ref: connection.clone(),
        },
    };
    FakeState {
        invocation,
        executor,
        grant,
        permit,
        egress,
        standing,
    }
}

#[tokio::test]
async fn a_new_invocation_is_not_evidence_of_prior_credential_rejection() {
    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    let context = context();
    let mut request = request();
    let mut original = context.acquisition_ref().clone();
    original.acquisition_id =
        MessageField::some(trogonai_credential_broker_proto::v1alpha1::AcquisitionId { sha256: vec![1; 32] });
    request.purpose = MessageField::some(AcquisitionPurpose {
        purpose: Some(acquisition_purpose::Purpose::Replacement(Box::new(
            trogonai_credential_broker_proto::v1alpha1::ReplaceRejectedAccess {
                original_acquisition_ref: MessageField::some(original),
                rejected_credential_generation: 1,
            },
        ))),
    });

    assert!(matches!(
        admission.admit(&context, &request).await,
        Err(AdmissionError::Unavailable)
    ));
}

#[test]
fn mcp_admission_requires_the_audited_binding_identity() {
    let mut evidence = fixture().invocation;
    evidence.mode = ConnectionUseMode::McpSession;
    evidence.proxy_binding_id = None;
    let binding = McpBindingId {
        value: BINDING.to_owned(),
    };
    let request = ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::McpSession(Box::new(McpGrantRef {
            grant_ref: MessageField::some(grant_ref()),
            credential_role: MessageField::some(role("access")),
            binding_id: MessageField::some(binding.clone()),
        }))),
    };
    let validate = |evidence: &InvocationEvidence| {
        validate_invocation(
            evidence,
            &evidence.tenant_id,
            &grant_ref(),
            &evidence.invocation_id,
            &evidence.correlation_id,
            evidence.mode,
            &request,
        )
    };

    assert_eq!(validate(&evidence), Err(AdmissionError::Denied("invocation binding")));
    evidence.mcp_binding_id = Some(McpBindingId {
        value: "another-binding".to_owned(),
    });
    assert_eq!(validate(&evidence), Err(AdmissionError::Denied("invocation binding")));
    evidence.mcp_binding_id = Some(binding);
    assert_eq!(validate(&evidence), Ok(()));
}

#[tokio::test]
async fn streaming_grant_requires_a_matching_release_profile() {
    let mut state = fixture();
    state
        .grant
        .terms
        .proxy_binding
        .get_or_insert_default()
        .transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    let facts = FakeFacts::new(state);
    let admission = test_admission(&facts);
    assert!(admission.admit(&context(), &request()).await.is_err());
    facts
        .state
        .lock()
        .unwrap()
        .standing
        .release
        .definition
        .proxy
        .get_or_insert_default()
        .transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    assert!(admission.admit(&context(), &request()).await.is_ok());
    facts
        .state
        .lock()
        .unwrap()
        .grant
        .terms
        .proxy_binding
        .get_or_insert_default()
        .transport_profile = HttpTransportProfile::FiniteBufferedHttpsV1.into();
    assert!(admission.admit(&context(), &request()).await.is_err());
}

#[tokio::test]
async fn admits_exact_invocation_tenant_and_registered_recipient() {
    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    let context = context();
    let request = request();

    let admitted = admission.admit(&context, &request).await.unwrap();

    assert_eq!(
        admitted.acceptance.invocation_id.as_option(),
        request.invocation_id.as_option()
    );
    assert_eq!(
        admitted.acceptance.correlation_id.as_option(),
        request.correlation_id.as_option()
    );
    let recipient = admitted.acceptance.recipient.as_option().unwrap();
    assert_eq!(recipient.principal_id.as_option().unwrap().value, RUNTIME_SERVICE);
    assert_eq!(recipient.reply_key_sha256, vec![9; 32]);
    assert!(context.can_call(&admitted.acceptance));
    assert!(context.verify_recipient(admitted.acceptance.recipient.as_option()));
    assert_eq!(admitted.acceptance.destination.as_option().unwrap(), &destination());
    assert_eq!(
        admitted.acceptance.credential_role.as_option().unwrap(),
        &role("access")
    );
}

#[tokio::test]
async fn request_fields_cannot_override_the_acknowledged_invocation() {
    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    let context = context();

    let mut other_invocation = request();
    other_invocation.invocation_id = MessageField::some(InvocationId {
        value: "invocation-2".to_owned(),
    });
    assert!(admission.admit(&context, &other_invocation).await.is_err());

    let mut other_correlation = request();
    other_correlation.correlation_id = MessageField::some(AuditCorrelationId {
        value: "audit-2".to_owned(),
    });
    assert!(admission.admit(&context, &other_correlation).await.is_err());

    let mut other_grant = request();
    other_grant.r#use = MessageField::some(ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProxyBindingRef {
                grant_ref: MessageField::some(ConnectionGrantRef {
                    grant_id: MessageField::some(ConnectionGrantId {
                        value: "grant-2".to_owned(),
                    }),
                    resource_parent: MessageField::some(project(PROJECT)),
                }),
                binding_id: MessageField::some(ProxyBindingId {
                    value: BINDING.to_owned(),
                }),
            },
        ))),
    });
    assert!(admission.admit(&context, &other_grant).await.is_err());

    let mut other_binding = request();
    other_binding.r#use = MessageField::some(ConnectorCredentialUse {
        binding: Some(connector_credential_use::Binding::HttpProxy(Box::new(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProxyBindingRef {
                grant_ref: MessageField::some(grant_ref()),
                binding_id: MessageField::some(ProxyBindingId {
                    value: "binding-2".to_owned(),
                }),
            },
        ))),
    });
    assert!(admission.admit(&context, &other_binding).await.is_err());
}

#[tokio::test]
async fn reauthorization_denies_stale_facts() {
    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    let context = context();
    let request = request();
    let admitted = admission.admit(&context, &request).await.unwrap();

    admission
        .reauthorize(&context, &admitted.lease, &admitted.acceptance)
        .await
        .unwrap();
    facts.update(|state| state.permit.policy_ref.stream_revision += 1);
    assert!(
        admission
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );

    let facts = FakeFacts::new(fixture());
    let admission2 = test_admission(&facts);
    let admitted = admission2.admit(&context, &request).await.unwrap();
    facts.update(|state| state.executor.recovery_fence += 1);
    assert!(
        admission2
            .reauthorize(&context, &admitted.lease, &admitted.acceptance)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn stale_acceptance_is_denied() {
    let mut state = fixture();
    state.invocation.accepted_at = SystemTime::now() - Duration::from_secs(3600);
    let facts = FakeFacts::new(state);
    let admission = test_admission(&facts);
    assert!(admission.admit(&context(), &request()).await.is_err());
}

#[tokio::test]
async fn grant_expiring_during_authority_reads_is_denied() {
    #[derive(Clone)]
    struct Clock {
        before: SystemTime,
        after: SystemTime,
        reads: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl EpochClock for Clock {
        fn system_time(&self) -> SystemTime {
            if self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
                self.before
            } else {
                self.after
            }
        }
    }

    let state = fixture();
    let clock = Clock {
        before: state.invocation.accepted_at,
        after: state.invocation.accepted_at + Duration::from_secs(301),
        reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
    };
    let facts = FakeFacts::new(state);
    let admission = NativeAdmission {
        invocations: facts.clone(),
        executors: facts.clone(),
        grants: facts.clone(),
        permits: facts.clone(),
        egress: facts.clone(),
        standing: facts,
        clock,
        invocation_window: DEFAULT_INVOCATION_WINDOW,
    };

    assert!(matches!(
        admission.admit(&context(), &request()).await,
        Err(AdmissionError::Denied("deadline expired"))
    ));
}

#[tokio::test]
async fn tenant_and_executor_scope_are_continuous() {
    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    let context = context();
    let request = request();

    facts.update(|state| state.invocation.tenant_id = node("other-tenant"));
    assert!(admission.admit(&context, &request).await.is_err());

    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    facts.update(|state| state.executor.tenant_id = node("other-tenant"));
    assert!(admission.admit(&context, &request).await.is_err());

    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    facts.update(|state| state.executor.project_scope = vec!["other-project".to_owned()]);
    assert!(admission.admit(&context, &request).await.is_err());
}

#[tokio::test]
async fn status_scope_is_tenant_project_and_executor_bound() {
    let facts = FakeFacts::new(fixture());
    let admission = test_admission(&facts);
    let caller = caller();
    let status_context = AdmissionContext::for_status(caller.clone(), acquisition_ref(node("tenant-node")));
    admission.authorize_status(&status_context).await.unwrap();

    let other_tenant = AdmissionContext::for_status(caller.clone(), acquisition_ref(node("other-tenant")));
    assert!(admission.authorize_status(&other_tenant).await.is_err());

    let mut other_project = acquisition_ref(node("tenant-node"));
    other_project.resource_parent = MessageField::some(project("other-project"));
    let other_project = AdmissionContext::for_status(caller.clone(), other_project);
    admission.authorize_status(&other_project).await.unwrap();

    facts.update(|state| state.executor.project_scope = vec![PROJECT.to_owned()]);
    admission.authorize_status(&status_context).await.unwrap();
    assert!(admission.authorize_status(&other_project).await.is_err());

    let acquire_context = context();
    assert!(admission.authorize_status(&acquire_context).await.is_err());

    facts.update(|state| state.executor.project_scope = vec!["other-project".to_owned()]);
    assert!(admission.authorize_status(&status_context).await.is_err());
}

#[tokio::test]
async fn unavailable_authorities_fail_closed() {
    let admission = NativeAdmission::new(
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
        UnavailableFacts,
    );
    let context = context();
    assert_eq!(
        admission.admit(&context, &request()).await.err(),
        Some(AdmissionError::Unavailable)
    );
    let status = AdmissionContext::for_status(caller(), acquisition_ref(node("tenant-node")));
    assert_eq!(
        admission.authorize_status(&status).await.err(),
        Some(AdmissionError::Unavailable)
    );
}
