#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_nats::jetstream::kv;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use ed25519_dalek::SigningKey;
use trogon_aauth_verify::TimeSource;
use trogon_connection_audit::{AuditAuthorization, AuditEventKind, relay_audit_event_id};
use trogon_connector_control::connection_grants::{ConnectionGrantRead, ConnectionGrantState};
use trogon_connector_control::connection_permissions::{ConnectionPermissionRead, ConnectionPermissionState};
use trogon_connector_control::runtime::ConnectorRuntime;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact, WorkloadUse as AuditWorkloadUse, connection_audit_fact,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ApiDestinationId, AuthorityCeiling, ConnectionGrantId, ConnectionGrantRef, ConnectionId, ConnectionOwner,
    ConnectionRef, ConnectionUseMode, ConnectorId, ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef,
    CredentialRoleName, Digest, HttpMethod, HttpRequestRestrictions, HttpRequestRule, HttpTransportProfile,
    InvocationId, ProjectResourceParent, ProviderAccountRef, ProviderScope, ProxyBinding, ProxyBindingId,
    ProxyBindingRef, connection_owner, provider_account_ref,
};
use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost;
use trogonai_connections_proto::access::v1alpha1::ProxyRequestContext;
use trogonai_connections_proto::catalog::v1alpha1::ConnectorReleaseStanding;
use trogonai_connections_proto::connections::v1alpha1::ConnectionLifecycle;
use trogonai_connections_proto::grants::state::v1alpha1 as grant_state;
use trogonai_connections_proto::grants::v1alpha1::{
    ConnectionGrantAudience, ConnectionGrantLifecycle, ConnectionGrantTerms, SessionAttemptHolder, WorkloadHolder,
    connection_grant_terms,
};
use trogonai_credential_broker_proto::v1alpha1::{acquisition_purpose, connector_credential_use};
use trogonai_identity_proto::trogonai::agents::agents::v1alpha1::{AgentConfigurationRef, AgentId, AgentRevisionRef};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId;
use trogonai_identity_proto::trogonai::platform::workload_identity::v1alpha1::{WorkloadPrincipal, WorkloadRole};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::{
    PolicyRuleKind, PolicyRuleRef, PolicySubject, policy_subject,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_policy_proto::connection_permissions::state::v1alpha1 as permission_state;
use trogonai_policy_proto::connection_permissions::v1alpha1::{
    ConnectionCeiling, ConnectionPermissionParent, ConnectionPermissionPolicy, ConnectionPermit, ConnectionTarget,
    WorkloadPurpose, connection_target,
};
use trogonai_session_references_proto::sessions::v1alpha1::SessionId;

mod signed_request_tests;
mod storage_redirect_tests;
mod workload_revalidation_tests;

use super::*;
use crate::execution::http_admission::WorkloadConfirmationKeyFuture;
use crate::execution::journaled_http::{AdmittedHttpBinding, HttpRequestFacts};
use crate::execution::{AdmittedInvocation, AttestedConfirmationKey, HttpGrantError};
use crate::journal::{RelayInvocationKey, protected_relay_stream_config};

const TENANT: &str = "tenant-a";
const GRANT_PROJECT: &str = "session-project";
const CONNECTION_PROJECT: &str = "custody-project";
const GRANT_ID: &str = "grant-1";
const BINDING_ID: &str = "binding-1";
const CONNECTION_ID: &str = "connection-1";
const CONNECTOR_ID: &str = "linear";
const RELEASE_ID: &str = "release-1";
const AGENT_ID: &str = "agent-1";

struct FixedClock(i64);

impl TimeSource for FixedClock {
    fn now(&self) -> i64 {
        self.0
    }
}

fn digest() -> Digest {
    Digest {
        algorithm: "sha256".to_owned(),
        value: vec![7; 32],
    }
}

fn project(value: &str) -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: value.to_owned(),
        }),
    }
}

fn grant_ref() -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: GRANT_ID.to_owned(),
        }),
        resource_parent: MessageField::some(project(GRANT_PROJECT)),
    }
}

fn binding_ref() -> ProxyBindingRef {
    ProxyBindingRef {
        grant_ref: MessageField::some(grant_ref()),
        binding_id: MessageField::some(ProxyBindingId {
            value: BINDING_ID.to_owned(),
        }),
    }
}

fn request_context() -> ProxyRequestContext {
    ProxyRequestContext {
        binding_ref: MessageField::some(binding_ref()),
        invocation_id: MessageField::some(InvocationId {
            value: "invocation-1".to_owned(),
        }),
        file_import_id: MessageField::none(),
        provider_account: MessageField::none(),
    }
}

fn provider_account(team: &str) -> ProviderAccountRef {
    ProviderAccountRef {
        account: Some(provider_account_ref::Account::SlackTeamId(team.to_owned())),
    }
}

fn file_import_id() -> FileImportId {
    FileImportId {
        value: "3f8f0e0a-8c52-5c2e-9e42-d0c2c0e6b1a0".to_owned(),
    }
}

fn workload_grant_ref(grant_id: &str) -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: grant_id.to_owned(),
        }),
        resource_parent: MessageField::some(project(CONNECTION_PROJECT)),
    }
}

fn workload_request_context(grant_ref: &ConnectionGrantRef) -> ProxyRequestContext {
    ProxyRequestContext {
        binding_ref: MessageField::some(ProxyBindingRef {
            grant_ref: MessageField::some(grant_ref.clone()),
            binding_id: MessageField::some(ProxyBindingId {
                value: BINDING_ID.to_owned(),
            }),
        }),
        invocation_id: MessageField::some(InvocationId {
            value: "invocation-1".to_owned(),
        }),
        file_import_id: MessageField::some(file_import_id()),
        provider_account: MessageField::some(provider_account("T123")),
    }
}

fn workload_principal() -> WorkloadPrincipal {
    WorkloadPrincipal {
        spiffe_id: "spiffe://example.test/files/replica-1".to_owned(),
        tenant: TENANT.to_owned(),
        project: "files".to_owned(),
        role: WorkloadRole::Files.into(),
        application_id: None,
    }
}

fn workload_holder() -> WorkloadHolder {
    WorkloadHolder {
        principal: MessageField::some(workload_principal()),
        purpose: WorkloadPurpose::FileImport.into(),
        provider_account: MessageField::some(provider_account("T123")),
    }
}

fn workload_permit_ref() -> PolicyRuleRef {
    PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: MessageField::some(PolicySubject {
            subject: Some(policy_subject::Subject::Workload(WorkloadRole::Files.into())),
        }),
        stream_revision: 1,
    }
}

fn workload_terms(grant_ref: &ConnectionGrantRef, key: &AttestedConfirmationKey) -> ConnectionGrantTerms {
    ConnectionGrantTerms {
        resource_parent: grant_ref.resource_parent.clone(),
        authority_ceiling: MessageField::some(AuthorityCeiling {
            scopes: vec![ProviderScope {
                value: "read".to_owned(),
            }],
            http_requests: MessageField::some(HttpRequestRestrictions {
                rules: vec![HttpRequestRule {
                    host: proxy_binding().upstream,
                    methods: vec![HttpMethod::Get.into()],
                    path_prefix: "/issues".to_owned(),
                }],
            }),
        }),
        confirmation_key_thumbprint: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: URL_SAFE_NO_PAD.decode(key.key_id()).expect("thumbprint"),
        }),
        admitting_permit_ref: MessageField::some(workload_permit_ref()),
        holder: Some(connection_grant_terms::Holder::Workload(Box::new(workload_holder()))),
        ..terms()
    }
}

fn grant_read_for(
    lifecycle: ConnectionGrantLifecycle,
    grant_ref: &ConnectionGrantRef,
    terms: ConnectionGrantTerms,
) -> ConnectionGrantRead {
    let mut read = grant_read_with_terms(lifecycle, terms);
    let present = read.state.present().cloned().expect("present grant");
    read.state = ConnectionGrantState(grant_state::State {
        state: Some(grant_state::state::State::Present(Box::new(
            grant_state::ConnectionGrant {
                grant_id: grant_ref.grant_id.clone(),
                resource_parent: grant_ref.resource_parent.clone(),
                ..present
            },
        ))),
    });
    read.stream_revision = 1;
    read
}

fn workload_permit_policy() -> ConnectionPermissionPolicy {
    ConnectionPermissionPolicy {
        permitted: vec![ConnectionPermit {
            target: MessageField::some(ConnectionTarget {
                target: Some(connection_target::Target::ConnectionId(Box::new(ConnectionId {
                    value: CONNECTION_ID.to_owned(),
                }))),
            }),
            modes: vec![ConnectionUseMode::HttpProxy.into()],
            ceiling: MessageField::none(),
            workload_purposes: vec![WorkloadPurpose::FileImport.into()],
        }],
    }
}

fn under_project_permit_policy() -> ConnectionPermissionPolicy {
    let mut policy = workload_permit_policy();
    policy.permitted[0].target = MessageField::some(ConnectionTarget {
        target: Some(connection_target::Target::Under(Box::new(
            trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionsUnder {
                project_id: MessageField::some(ProjectId {
                    value: CONNECTION_PROJECT.to_owned(),
                }),
            },
        ))),
    });
    policy
}

fn workload_permit_read(policy: Option<ConnectionPermissionPolicy>) -> ConnectionPermissionRead {
    permit_read_for_subject(
        policy,
        PolicySubject {
            subject: Some(policy_subject::Subject::Workload(WorkloadRole::Files.into())),
        },
    )
}

fn attested_key(seed: u8) -> AttestedConfirmationKey {
    let signing = SigningKey::from_bytes(&[seed; 32]);
    AttestedConfirmationKey::from_ed25519_public_key(signing.verifying_key().to_bytes()).expect("attested key")
}

#[derive(Clone)]
struct GrantMap(Vec<(ConnectionGrantRef, ConnectionGrantRead)>);

impl ConnectionGrantSource for GrantMap {
    async fn load(&self, reference: &ConnectionGrantRef) -> Result<ConnectionGrantRead, IngressAdmissionError> {
        self.0
            .iter()
            .find(|(candidate, _)| candidate == reference)
            .map(|(_, read)| read.clone())
            .ok_or(IngressAdmissionError::GrantMismatch)
    }
}

#[derive(Clone)]
struct WorkloadKeys {
    principal: WorkloadPrincipal,
    keys: Vec<AttestedConfirmationKey>,
}

impl WorkloadConfirmationKeySource for WorkloadKeys {
    fn key_for<'a>(
        &'a self,
        principal: &'a WorkloadPrincipal,
        thumbprint: &'a Digest,
    ) -> WorkloadConfirmationKeyFuture<'a> {
        let result = if principal != &self.principal {
            Err(WorkloadConfirmationKeyError::NotFound)
        } else {
            self.keys
                .iter()
                .find(|key| key.require_grant_thumbprint(thumbprint).is_ok())
                .cloned()
                .ok_or(WorkloadConfirmationKeyError::NotFound)
        };
        Box::pin(async move { result })
    }
}

fn proxy_binding() -> ProxyBinding {
    ProxyBinding {
        binding_id: MessageField::some(ProxyBindingId {
            value: BINDING_ID.to_owned(),
        }),
        relay_origin: "https://relay.example.invalid".to_owned(),
        upstream: MessageField::some(EgressHost {
            host: "api.example.invalid".to_owned(),
            port: 443,
        }),
        credential_role: MessageField::some(CredentialRoleName {
            value: "access".to_owned(),
        }),
        api_destination_id: MessageField::some(ApiDestinationId {
            value: "api".to_owned(),
        }),
        transport_profile: HttpTransportProfile::HTTP_TRANSPORT_PROFILE_FINITE_BUFFERED_HTTPS_V1.into(),
    }
}

fn admitted_binding() -> AdmittedHttpBinding {
    AdmittedHttpBinding::new(proxy_binding(), grant_ref(), 1).expect("binding")
}

fn connection_ref() -> ConnectionRef {
    ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: CONNECTION_ID.to_owned(),
        }),
        configuration_digest: MessageField::some(digest()),
        connector_release_ref: MessageField::some(ConnectorReleaseRef {
            release_id: MessageField::some(ConnectorReleaseId {
                value: RELEASE_ID.to_owned(),
            }),
            definition_digest: MessageField::some(digest()),
            resource_parent: MessageField::some(ConnectorReleaseParent {
                connector_id: MessageField::some(ConnectorId {
                    value: CONNECTOR_ID.to_owned(),
                }),
            }),
        }),
        resource_parent: MessageField::some(project(CONNECTION_PROJECT)),
    }
}

fn permit_ref() -> PolicyRuleRef {
    PolicyRuleRef {
        kind: PolicyRuleKind::ConnectionPermission.into(),
        subject: MessageField::some(PolicySubject {
            subject: Some(policy_subject::Subject::AgentId(Box::new(AgentId {
                value: AGENT_ID.to_owned(),
            }))),
        }),
        stream_revision: 1,
    }
}

fn terms() -> ConnectionGrantTerms {
    ConnectionGrantTerms {
        connection_ref: MessageField::some(connection_ref()),
        authorization_generation: 1,
        authority_ceiling: MessageField::some(AuthorityCeiling {
            scopes: vec![ProviderScope {
                value: "read".to_owned(),
            }],
            http_requests: MessageField::none(),
        }),
        mode: ConnectionUseMode::HttpProxy.into(),
        confirmation_key_thumbprint: MessageField::some(digest()),
        audience: ConnectionGrantAudience::HttpProxy.into(),
        admitting_permit_ref: MessageField::some(permit_ref()),
        expires_at: MessageField::some(Timestamp {
            seconds: 2_000,
            ..Default::default()
        }),
        proxy_binding: MessageField::some(proxy_binding()),
        mcp_binding: MessageField::none(),
        resource_parent: MessageField::some(project(GRANT_PROJECT)),
        holder: Some(connection_grant_terms::Holder::SessionAttempt(Box::new(
            SessionAttemptHolder {
                session_id: MessageField::some(SessionId {
                    value: "session-1".to_owned(),
                }),
                execution_attempt_id: "attempt-1".to_owned(),
                agent_revision_ref: MessageField::some(AgentRevisionRef {
                    agent_id: AGENT_ID.to_owned(),
                    revision_number: 1,
                    configuration: MessageField::some(AgentConfigurationRef::default()),
                }),
                plan_digest: MessageField::some(digest()),
            },
        ))),
    }
}

fn session_holder(terms: &ConnectionGrantTerms) -> &SessionAttemptHolder {
    match terms.holder.as_ref() {
        Some(connection_grant_terms::Holder::SessionAttempt(holder)) => holder,
        _ => panic!("expected SessionAttempt holder"),
    }
}

fn grant_read(lifecycle: ConnectionGrantLifecycle) -> ConnectionGrantRead {
    ConnectionGrantRead {
        state: ConnectionGrantState(grant_state::State {
            state: Some(grant_state::state::State::Present(Box::new(
                grant_state::ConnectionGrant {
                    grant_id: MessageField::some(ConnectionGrantId {
                        value: GRANT_ID.to_owned(),
                    }),
                    terms: MessageField::some(terms()),
                    lifecycle: lifecycle.into(),
                    revocation_reason: None,
                    resource_parent: MessageField::some(project(GRANT_PROJECT)),
                },
            ))),
        }),
        stream_revision: 1,
    }
}

fn grant_read_with_terms(lifecycle: ConnectionGrantLifecycle, terms: ConnectionGrantTerms) -> ConnectionGrantRead {
    let present = grant_read(lifecycle).state.present().cloned().expect("present grant");
    ConnectionGrantRead {
        state: ConnectionGrantState(grant_state::State {
            state: Some(grant_state::state::State::Present(Box::new(
                grant_state::ConnectionGrant {
                    terms: MessageField::some(terms),
                    ..present
                },
            ))),
        }),
        stream_revision: 1,
    }
}

fn permit_policy() -> ConnectionPermissionPolicy {
    ConnectionPermissionPolicy {
        permitted: vec![ConnectionPermit {
            target: MessageField::some(ConnectionTarget {
                target: Some(connection_target::Target::ConnectionId(Box::new(ConnectionId {
                    value: CONNECTION_ID.to_owned(),
                }))),
            }),
            modes: vec![ConnectionUseMode::HttpProxy.into()],
            ceiling: MessageField::none(),
            workload_purposes: Vec::new(),
        }],
    }
}

fn restricted_permit_policy(methods: Vec<HttpMethod>, path_prefix: &str) -> ConnectionPermissionPolicy {
    ConnectionPermissionPolicy {
        permitted: vec![ConnectionPermit {
            target: MessageField::some(ConnectionTarget {
                target: Some(connection_target::Target::ConnectionId(Box::new(ConnectionId {
                    value: CONNECTION_ID.to_owned(),
                }))),
            }),
            modes: vec![ConnectionUseMode::HttpProxy.into()],
            ceiling: MessageField::some(ConnectionCeiling {
                connector_id: MessageField::some(ConnectorId {
                    value: CONNECTOR_ID.to_owned(),
                }),
                scopes: Vec::new(),
                mcp_tools: Vec::new(),
                http_requests: MessageField::some(HttpRequestRestrictions {
                    rules: vec![HttpRequestRule {
                        host: MessageField::some(EgressHost {
                            host: "api.example.invalid".to_owned(),
                            port: 443,
                        }),
                        methods: methods.into_iter().map(Into::into).collect(),
                        path_prefix: path_prefix.to_owned(),
                    }],
                }),
            }),
            workload_purposes: Vec::new(),
        }],
    }
}

fn permit_read(policy: Option<ConnectionPermissionPolicy>) -> ConnectionPermissionRead {
    permit_read_for_subject(
        policy,
        PolicySubject {
            subject: Some(policy_subject::Subject::AgentId(Box::new(AgentId {
                value: AGENT_ID.to_owned(),
            }))),
        },
    )
}

fn permit_read_for_subject(
    policy: Option<ConnectionPermissionPolicy>,
    subject: PolicySubject,
) -> ConnectionPermissionRead {
    ConnectionPermissionRead {
        subject: subject.clone(),
        state: ConnectionPermissionState(permission_state::State {
            state: Some(permission_state::state::State::Initialized(Box::new(
                permission_state::InitializedConnectionPermission {
                    subject: MessageField::some(subject.clone()),
                    policy: match policy {
                        Some(policy) => MessageField::some(policy),
                        None => MessageField::none(),
                    },
                    provisioning_id: Some("provisioning-1".to_owned()),
                    resource_parent: MessageField::some(ConnectionPermissionParent {
                        subject: MessageField::some(subject),
                    }),
                },
            ))),
        }),
        stream_revision: 1,
    }
}

fn live_connection() -> LiveConnection {
    let reference = connection_ref();
    LiveConnection {
        connection_ref: reference.clone(),
        configuration_digest: digest(),
        lifecycle: ConnectionLifecycle::Active,
        authorization_generation: 1,
        authentication: LiveHttpAuthentication::Credentialed(vec![CredentialRoleName {
            value: "access".to_owned(),
        }]),
        granted_scopes: vec![ProviderScope {
            value: "read".to_owned(),
        }],
        owner: ConnectionOwner {
            owner: Some(connection_owner::Owner::Project(Box::new(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProjectOwner {
                    project_id: MessageField::some(ProjectId {
                        value: CONNECTION_PROJECT.to_owned(),
                    }),
                },
            ))),
        },
        release_ref: reference
            .connector_release_ref
            .as_option()
            .cloned()
            .expect("release ref"),
        release_standing: ConnectorReleaseStanding::Published,
        app_lifecycle: None,
        stream_revision: 1,
    }
}

fn person_owned_connection(principal: Option<&str>) -> LiveConnection {
    let mut connection = live_connection();
    connection.owner = ConnectionOwner {
        owner: Some(connection_owner::Owner::Person(Box::new(
            trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PersonOwner {
                principal_id: match principal {
                    Some(value) => MessageField::some(PrincipalId {
                        value: value.to_owned(),
                    }),
                    None => MessageField::none(),
                },
            },
        ))),
    };
    connection
}

#[derive(Clone)]
struct FakeGrants(Result<ConnectionGrantRead, IngressAdmissionError>);

impl ConnectionGrantSource for FakeGrants {
    async fn load(&self, _reference: &ConnectionGrantRef) -> Result<ConnectionGrantRead, IngressAdmissionError> {
        self.0.clone()
    }
}

#[derive(Clone)]
struct FakePermits(Result<ConnectionPermissionRead, IngressAdmissionError>);

impl ConnectionPermitSource for FakePermits {
    async fn load(&self, _reference: &PolicyRuleRef) -> Result<ConnectionPermissionRead, IngressAdmissionError> {
        self.0.clone()
    }
}

#[derive(Clone)]
struct FakeConnections(Result<Option<LiveConnection>, IngressAdmissionError>);

impl LiveConnectionSource for FakeConnections {
    async fn load(&self, _reference: &ConnectionRef) -> Result<Option<LiveConnection>, IngressAdmissionError> {
        self.0.clone()
    }
}

#[derive(Clone, Default)]
struct FakeAudit {
    facts: Arc<Mutex<Vec<(AuditFactKey, String, ConnectionAuditFact)>>>,
    fail: bool,
}

impl ConnectionAuditSink for FakeAudit {
    async fn append(
        &self,
        key: &AuditFactKey,
        event_id: &str,
        fact: &ConnectionAuditFact,
    ) -> Result<AuditReceipt, IngressAdmissionError> {
        if self.fail {
            return Err(IngressAdmissionError::AuditUnavailable { retry_after: None });
        }
        self.facts
            .lock()
            .unwrap()
            .push((key.clone(), event_id.to_owned(), fact.clone()));
        Ok(AuditReceipt {
            stream: "CONNECTION_AUDIT".to_owned(),
            sequence: 1,
        })
    }
}

fn adapter(
    grants: FakeGrants,
    permits: FakePermits,
    connections: FakeConnections,
    audit: FakeAudit,
) -> ConnectorIngressAdmission<FakeGrants, FakePermits, FakeConnections, FakeAudit> {
    ConnectorIngressAdmission::new(grants, permits, connections, audit).with_clock(Arc::new(FixedClock(1_000)))
}

fn valid_adapter() -> ConnectorIngressAdmission<FakeGrants, FakePermits, FakeConnections, FakeAudit> {
    adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
}

fn context<'a>(
    binding: &'a AdmittedHttpBinding,
    invocation_id: &'a InvocationId,
    binding_ref: &'a ProxyBindingRef,
) -> IngressAdmissionContext<'a> {
    context_with(
        binding,
        invocation_id,
        binding_ref,
        "POST",
        "https://relay.example.invalid/v1/connection-proxy/issues",
    )
}

fn context_with<'a>(
    binding: &'a AdmittedHttpBinding,
    invocation_id: &'a InvocationId,
    binding_ref: &'a ProxyBindingRef,
    method: &'a str,
    target_uri: &'a str,
) -> IngressAdmissionContext<'a> {
    IngressAdmissionContext::for_test(TENANT, binding, invocation_id, binding_ref, 7, 123, method, target_uri)
}

#[tokio::test]
async fn admits_live_grant_permit_and_binding() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref_value = binding_ref();
    let context = context(&binding, &invocation, &binding_ref_value);
    let admission = valid_adapter().admit(context).await.expect("admit");

    let granted = admission.granted_use().expect("Session use");
    assert!(admission.workload_use().is_none());
    assert_eq!(
        granted.session_id.as_option(),
        session_holder(&terms()).session_id.as_option()
    );
    assert_eq!(granted.execution_attempt_id, "attempt-1");
    assert_eq!(granted.grant_ref.as_option(), Some(&grant_ref()));
    let Some(connector_credential_use::Binding::HttpProxy(use_binding)) = admission.credential_use().binding.as_ref()
    else {
        panic!("expected HTTP proxy use");
    };
    assert_eq!(
        use_binding.binding_id.as_option(),
        binding_ref_value.binding_id.as_option()
    );
    assert_eq!(use_binding.grant_ref.as_option(), Some(&grant_ref()));
    assert!(!admission.correlation_id().value.is_empty());
    assert!(matches!(
        admission.purpose().purpose,
        Some(acquisition_purpose::Purpose::Initial(_))
    ));
}

#[tokio::test]
async fn refuses_a_binding_that_is_not_the_grants_proxy_binding() {
    let mut grant = grant_read(ConnectionGrantLifecycle::Activated);
    let mut other = proxy_binding();
    other.binding_id = MessageField::some(ProxyBindingId {
        value: "other-binding".to_owned(),
    });
    grant.state = ConnectionGrantState(grant_state::State {
        state: Some(grant_state::state::State::Present(Box::new(
            grant_state::ConnectionGrant {
                terms: MessageField::some(ConnectionGrantTerms {
                    proxy_binding: MessageField::some(other),
                    ..terms()
                }),
                ..grant.state.present().cloned().unwrap()
            },
        ))),
    });
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant)),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("binding mismatch must refuse");
    assert_eq!(error, IngressAdmissionError::GrantMismatch);
}

#[tokio::test]
async fn refuses_a_superseded_connection_generation() {
    let mut connection = live_connection();
    connection.authorization_generation = 2;
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(connection))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("superseded generation must refuse");
    assert_eq!(error, IngressAdmissionError::ConnectionSuperseded);
}

#[tokio::test]
async fn refuses_a_permit_that_does_not_reach_the_connection() {
    let mut policy = permit_policy();
    policy.permitted[0].target = MessageField::some(ConnectionTarget {
        target: Some(connection_target::Target::ConnectionId(Box::new(ConnectionId {
            value: "another-connection".to_owned(),
        }))),
    });
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(policy)))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("permit target must refuse");
    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn refuses_a_cleared_permit() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(None))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("cleared permit must refuse");
    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn live_permit_restrictions_enforce_method_and_path() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let policy = restricted_permit_policy(vec![HttpMethod::HTTP_METHOD_GET], "/issues");
    let adapter = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(policy)))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    );
    let binding_ref_value = binding_ref();

    let error = adapter
        .admit(context(&binding, &invocation, &binding_ref_value))
        .await
        .expect_err("POST must not satisfy a GET-only permit");
    assert_eq!(error, IngressAdmissionError::NotPermitted);

    adapter
        .admit(context_with(
            &binding,
            &invocation,
            &binding_ref_value,
            "GET",
            "https://relay.example.invalid/v1/connection-proxy/issues",
        ))
        .await
        .expect("matching method and path");

    let error = adapter
        .admit(context_with(
            &binding,
            &invocation,
            &binding_ref_value,
            "GET",
            "https://relay.example.invalid/v1/connection-proxy/issues-old",
        ))
        .await
        .expect_err("path prefix must respect a segment boundary");
    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn grant_authority_restrictions_are_enforced_before_the_permit() {
    let mut grant = grant_read(ConnectionGrantLifecycle::Activated);
    let mut restricted_terms = terms();
    restricted_terms.authority_ceiling = MessageField::some(AuthorityCeiling {
        scopes: vec![ProviderScope {
            value: "read".to_owned(),
        }],
        http_requests: MessageField::some(HttpRequestRestrictions {
            rules: vec![HttpRequestRule {
                host: MessageField::some(EgressHost {
                    host: "api.example.invalid".to_owned(),
                    port: 443,
                }),
                methods: vec![HttpMethod::HTTP_METHOD_POST.into()],
                path_prefix: "/other".to_owned(),
            }],
        }),
    });
    grant.state = ConnectionGrantState(grant_state::State {
        state: Some(grant_state::state::State::Present(Box::new(
            grant_state::ConnectionGrant {
                terms: MessageField::some(restricted_terms),
                ..grant.state.present().cloned().unwrap()
            },
        ))),
    });
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref_value = binding_ref();
    let error = adapter(
        FakeGrants(Ok(grant)),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref_value))
    .await
    .expect_err("grant restriction must refuse");
    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn refuses_live_scopes_wider_than_the_authority_ceiling() {
    let mut connection = live_connection();
    connection.granted_scopes.push(ProviderScope {
        value: "write".to_owned(),
    });
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(connection))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("widened authority must refuse");
    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn refuses_expired_and_revoked_grants() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };

    let mut expired_terms = terms();
    expired_terms.expires_at = MessageField::some(Timestamp {
        seconds: 999,
        ..Default::default()
    });
    let mut expired = grant_read(ConnectionGrantLifecycle::Activated);
    expired.state = ConnectionGrantState(grant_state::State {
        state: Some(grant_state::state::State::Present(Box::new(
            grant_state::ConnectionGrant {
                terms: MessageField::some(expired_terms),
                ..expired.state.present().cloned().unwrap()
            },
        ))),
    });
    let error = adapter(
        FakeGrants(Ok(expired)),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("expired grant must refuse");
    assert_eq!(error, IngressAdmissionError::ConnectionUnavailable);

    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Revoked))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("revoked grant must refuse");
    assert_eq!(error, IngressAdmissionError::ConnectionUnavailable);
}

#[tokio::test]
async fn records_the_accepted_fact_and_returns_its_durable_ack() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref_value = binding_ref();
    let context = context(&binding, &invocation, &binding_ref_value);
    let audit = FakeAudit::default();
    let adapter = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        audit.clone(),
    );
    let admission = adapter.admit(context).await.expect("admit");
    let acknowledgement = adapter
        .record_acceptance(context, &admission)
        .await
        .expect("acceptance");

    assert_eq!(acknowledgement.stream(), "CONNECTION_AUDIT");
    assert_eq!(acknowledgement.sequence(), 1);
    assert_eq!(acknowledgement.invocation_id(), &invocation);
    assert_eq!(acknowledgement.correlation_id(), admission.correlation_id());
    assert!(acknowledgement.event_id().starts_with("connection-proxy-audit-v1/"));

    let facts = audit.facts.lock().unwrap();
    let (key, event_id, fact) = facts.first().expect("one fact");
    assert_eq!(event_id, acknowledgement.event_id());
    assert_eq!(key.correlation(), admission.correlation_id());
    assert_eq!(key.tenant().value, TENANT);
    assert_eq!(key.invocation(), &invocation);
    assert_eq!(key.grant_ref(), Some(&grant_ref()));
    assert_eq!(key.connection(), &connection_ref());
    assert_eq!(fact.invocation_id.as_option(), Some(&invocation));
    assert_eq!(
        fact.tenant.as_option().map(|tenant| tenant.value.as_str()),
        Some(TENANT)
    );
    assert_eq!(fact.authorization_generation, Some(1));
    assert_eq!(
        fact.mode.as_ref().and_then(|mode| mode.as_known()),
        Some(ConnectionUseMode::HttpProxy)
    );
    assert_eq!(
        fact.proxy_binding_id.as_option(),
        binding_ref_value.binding_id.as_option()
    );
    assert_eq!(fact.permit_ref.as_option(), Some(&permit_ref()));
    let Some(connection_audit_fact::Fact::Accepted(accepted)) = fact.fact.as_ref() else {
        panic!("expected accepted fact");
    };
    assert_eq!(accepted.request_bytes, 123);
    assert!(accepted.budget_decisions.is_empty());
}

#[tokio::test]
async fn acceptance_audit_uses_the_request_grant() {
    let mut request_grant = grant_ref();
    request_grant.grant_id = MessageField::some(ConnectionGrantId {
        value: "grant-b".to_owned(),
    });
    let binding = AdmittedHttpBinding::new(proxy_binding(), request_grant.clone(), 1).expect("binding");
    let binding_ref = ProxyBindingRef {
        grant_ref: MessageField::some(request_grant.clone()),
        binding_id: MessageField::some(ProxyBindingId {
            value: BINDING_ID.to_owned(),
        }),
    };
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let mut stored = grant_read(ConnectionGrantLifecycle::Activated);
    let present = stored.state.present().cloned().unwrap();
    stored.state = ConnectionGrantState(grant_state::State {
        state: Some(grant_state::state::State::Present(Box::new(
            grant_state::ConnectionGrant {
                grant_id: request_grant.grant_id.clone(),
                ..present
            },
        ))),
    });
    let audit = FakeAudit::default();
    let adapter = adapter(
        FakeGrants(Ok(stored)),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        audit.clone(),
    );
    let context = context(&binding, &invocation, &binding_ref);
    let admission = adapter.admit(context).await.expect("admit");
    adapter
        .record_acceptance(context, &admission)
        .await
        .expect("acceptance");

    let facts = audit.facts.lock().unwrap();
    assert_eq!(facts[0].0.grant_ref(), Some(&request_grant));
}

#[tokio::test]
async fn person_owned_connections_carry_delegation() {
    let connection = person_owned_connection(Some("person-1"));
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref_value = binding_ref();
    let context = context(&binding, &invocation, &binding_ref_value);
    let audit = FakeAudit::default();
    let adapter = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(connection))),
        audit.clone(),
    );
    let admission = adapter.admit(context).await.expect("admit");
    adapter
        .record_acceptance(context, &admission)
        .await
        .expect("acceptance");

    let facts = audit.facts.lock().unwrap();
    let delegation = facts[0].2.delegation.as_option().expect("delegation must be present");
    assert_eq!(
        delegation.owner.as_option().map(|owner| owner.value.as_str()),
        Some("person-1")
    );
    assert_eq!(delegation.delegating_permit_ref.as_option(), Some(&permit_ref()));
}

#[tokio::test]
async fn person_owned_connections_refuse_non_agent_delegates() {
    let subject = PolicySubject {
        subject: Some(policy_subject::Subject::Node(Box::new(NodeId {
            value: "node-1".to_owned(),
        }))),
    };
    let mut grant_terms = terms();
    grant_terms.admitting_permit_ref = MessageField::some(PolicyRuleRef {
        subject: MessageField::some(subject.clone()),
        ..permit_ref()
    });
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read_with_terms(
            ConnectionGrantLifecycle::Activated,
            grant_terms,
        ))),
        FakePermits(Ok(permit_read_for_subject(Some(permit_policy()), subject))),
        FakeConnections(Ok(Some(person_owned_connection(Some("person-1"))))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("a person-owned connection must not delegate to a node");

    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn person_owned_connections_refuse_project_targets() {
    let mut policy = permit_policy();
    policy.permitted[0].target = MessageField::some(ConnectionTarget {
        target: Some(connection_target::Target::Under(Box::new(
            trogonai_policy_proto::connection_permissions::v1alpha1::ConnectionsUnder {
                project_id: MessageField::some(ProjectId {
                    value: CONNECTION_PROJECT.to_owned(),
                }),
            },
        ))),
    });
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(policy)))),
        FakeConnections(Ok(Some(person_owned_connection(Some("person-1"))))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("a custody-project target must not reach a person-owned connection");

    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn person_owned_connections_refuse_a_missing_owner_principal() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(person_owned_connection(None)))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("a person owner without a principal is not a delegation");

    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn connections_without_an_owner_are_refused() {
    let mut connection = live_connection();
    connection.owner = ConnectionOwner { owner: None };
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let error = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(connection))),
        FakeAudit::default(),
    )
    .admit(context(&binding, &invocation, &binding_ref()))
    .await
    .expect_err("a missing owner must fail closed");

    assert_eq!(error, IngressAdmissionError::NotPermitted);
}

#[tokio::test]
async fn audit_failure_is_reported_as_unavailable() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref_value = binding_ref();
    let context = context(&binding, &invocation, &binding_ref_value);
    let audit = FakeAudit {
        fail: true,
        ..FakeAudit::default()
    };
    let adapter = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        audit,
    );
    let admission = adapter.admit(context).await.expect("admit");
    let error = adapter
        .record_acceptance(context, &admission)
        .await
        .expect_err("audit failure must refuse");
    assert!(matches!(error, IngressAdmissionError::AuditUnavailable { .. }));
}

#[tokio::test]
async fn revalidation_rechecks_live_permit_and_generation() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let request = RevalidationRequest::new(TENANT.to_owned(), invocation.clone(), &binding);
    let valid = valid_adapter();
    let authority = valid.revalidate(request.clone()).await.expect("revalidate");
    assert_eq!(authority.authorization_generation(), 1);

    let cleared = adapter_with_permit(None);
    assert_eq!(
        cleared.revalidate(request.clone()).await.unwrap_err(),
        IngressAdmissionError::NotPermitted
    );

    let mut connection = live_connection();
    connection.authorization_generation = 2;
    let superseded = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(connection))),
        FakeAudit::default(),
    );
    assert_eq!(
        superseded.revalidate(request).await.unwrap_err(),
        IngressAdmissionError::ConnectionSuperseded
    );
}

#[tokio::test]
async fn revalidation_enforces_request_restrictions_when_facts_are_available() {
    let binding = admitted_binding();
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let adapter = adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(Some(restricted_permit_policy(
            vec![HttpMethod::HTTP_METHOD_GET],
            "/issues",
        ))))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    );
    let request = RevalidationRequest::new(TENANT.to_owned(), invocation.clone(), &binding).with_request_facts(Some(
        HttpRequestFacts::new("POST", "https://relay.example.invalid/v1/connection-proxy/issues"),
    ));
    assert_eq!(
        adapter.revalidate(request).await.unwrap_err(),
        IngressAdmissionError::NotPermitted
    );

    let request = RevalidationRequest::new(TENANT.to_owned(), invocation, &binding).with_request_facts(Some(
        HttpRequestFacts::new("GET", "https://relay.example.invalid/v1/connection-proxy/issues"),
    ));
    assert_eq!(
        adapter
            .revalidate(request)
            .await
            .expect("matching request")
            .authorization_generation(),
        1
    );
}

fn adapter_with_permit(
    policy: Option<ConnectionPermissionPolicy>,
) -> ConnectorIngressAdmission<FakeGrants, FakePermits, FakeConnections, FakeAudit> {
    adapter(
        FakeGrants(Ok(grant_read(ConnectionGrantLifecycle::Activated))),
        FakePermits(Ok(permit_read(policy))),
        FakeConnections(Ok(Some(live_connection()))),
        FakeAudit::default(),
    )
}

#[tokio::test]
async fn resolver_selects_the_grant_confirmation_key() {
    let artifact: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/connector-relay-signatures-v1.json"
    ))
    .expect("fixture");
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).expect("key");
    let thumbprint = Digest {
        algorithm: "sha256".to_owned(),
        value: URL_SAFE_NO_PAD.decode(key.key_id()).expect("thumbprint"),
    };
    let mut grant_terms = terms();
    grant_terms.confirmation_key_thumbprint = MessageField::some(thumbprint);
    let mut grant = grant_read(ConnectionGrantLifecycle::Activated);
    grant.state = ConnectionGrantState(grant_state::State {
        state: Some(grant_state::state::State::Present(Box::new(
            grant_state::ConnectionGrant {
                terms: MessageField::some(grant_terms),
                ..grant.state.present().cloned().unwrap()
            },
        ))),
    });
    let resolver = ConnectorHttpGrantResolver::new(
        FakeGrants(Ok(grant)),
        vec![proxy_binding()],
        ConfirmationKeyring::new(vec![key]).expect("keyring"),
    )
    .expect("resolver")
    .with_clock(Arc::new(FixedClock(1_000)));

    let resolved = resolver.resolve(&request_context()).await.expect("resolved grant");

    assert_eq!(resolved.binding().grant(), &grant_ref());
    assert_eq!(resolved.binding().grant_expires_at(), Some(2_000));
}

#[tokio::test]
async fn resolver_refuses_a_grant_without_a_holder() {
    let artifact: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/connector-relay-signatures-v1.json"
    ))
    .expect("fixture");
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).expect("key");
    let thumbprint = Digest {
        algorithm: "sha256".to_owned(),
        value: URL_SAFE_NO_PAD.decode(key.key_id()).expect("thumbprint"),
    };
    let mut grant_terms = terms();
    grant_terms.holder = None;
    grant_terms.confirmation_key_thumbprint = MessageField::some(thumbprint);
    let resolver = ConnectorHttpGrantResolver::new(
        FakeGrants(Ok(grant_read_with_terms(
            ConnectionGrantLifecycle::Activated,
            grant_terms,
        ))),
        vec![proxy_binding()],
        ConfirmationKeyring::new(vec![key]).expect("keyring"),
    )
    .expect("resolver")
    .with_clock(Arc::new(FixedClock(1_000)));

    assert_eq!(
        resolver.resolve(&request_context()).await.unwrap_err(),
        HttpGrantError::UnsupportedHolder
    );
}

#[tokio::test]
async fn resolver_refuses_unknown_and_revoked_grants() {
    let artifact: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/connector-relay-signatures-v1.json"
    ))
    .expect("fixture");
    let key = AttestedConfirmationKey::from_public_jwk(&artifact["public_jwk"]).expect("key");
    let thumbprint = Digest {
        algorithm: "sha256".to_owned(),
        value: URL_SAFE_NO_PAD.decode(key.key_id()).expect("thumbprint"),
    };
    let mut grant_terms = terms();
    grant_terms.confirmation_key_thumbprint = MessageField::some(thumbprint);
    let mut revoked = grant_read(ConnectionGrantLifecycle::Revoked);
    revoked.state = ConnectionGrantState(grant_state::State {
        state: Some(grant_state::state::State::Present(Box::new(
            grant_state::ConnectionGrant {
                terms: MessageField::some(grant_terms),
                ..revoked.state.present().cloned().unwrap()
            },
        ))),
    });
    let revoked_resolver = ConnectorHttpGrantResolver::new(
        FakeGrants(Ok(revoked)),
        vec![proxy_binding()],
        ConfirmationKeyring::new(vec![key.clone()]).expect("keyring"),
    )
    .expect("resolver")
    .with_clock(Arc::new(FixedClock(1_000)));
    assert_eq!(
        revoked_resolver.resolve(&request_context()).await.unwrap_err(),
        HttpGrantError::GrantUnavailable
    );

    let unknown_resolver = ConnectorHttpGrantResolver::new(
        FakeGrants(Err(IngressAdmissionError::GrantMismatch)),
        vec![proxy_binding()],
        ConfirmationKeyring::new(vec![key]).expect("keyring"),
    )
    .expect("resolver")
    .with_clock(Arc::new(FixedClock(1_000)));
    assert_eq!(
        unknown_resolver.resolve(&request_context()).await.unwrap_err(),
        HttpGrantError::UnknownGrant
    );
}

#[tokio::test]
async fn resolver_loads_two_workload_grants_and_their_attested_keys_through_one_relay() {
    let grant_a = workload_grant_ref("grant-a");
    let grant_b = workload_grant_ref("grant-b");
    let key_a = attested_key(11);
    let key_b = attested_key(12);
    let resolver = ConnectorHttpGrantResolver::new(
        GrantMap(vec![
            (
                grant_a.clone(),
                grant_read_for(
                    ConnectionGrantLifecycle::Activated,
                    &grant_a,
                    workload_terms(&grant_a, &key_a),
                ),
            ),
            (
                grant_b.clone(),
                grant_read_for(
                    ConnectionGrantLifecycle::Activated,
                    &grant_b,
                    workload_terms(&grant_b, &key_b),
                ),
            ),
        ]),
        vec![proxy_binding()],
        ConfirmationKeyring::new(vec![attested_key(99)]).expect("session keyring"),
    )
    .expect("resolver")
    .with_tenant(TENANT)
    .with_workload_keys(Arc::new(WorkloadKeys {
        principal: workload_principal(),
        keys: vec![key_a.clone(), key_b.clone()],
    }))
    .with_clock(Arc::new(FixedClock(1_000)));

    let resolved_a = resolver
        .resolve(&workload_request_context(&grant_a))
        .await
        .expect("grant a");
    let resolved_b = resolver
        .resolve(&workload_request_context(&grant_b))
        .await
        .expect("grant b");

    assert!(resolved_a.binding().is_workload());
    assert!(resolved_b.binding().is_workload());
    assert_eq!(resolved_a.binding().grant(), &grant_a);
    assert_eq!(resolved_b.binding().grant(), &grant_b);
    assert_eq!(resolved_a.confirmation_key().key_id(), key_a.key_id());
    assert_eq!(resolved_b.confirmation_key().key_id(), key_b.key_id());
}

#[tokio::test]
async fn resolver_refuses_wrong_workload_purpose_account_and_holder() {
    let grant = workload_grant_ref("grant-workload");
    let key = attested_key(21);
    let resolver = |terms, keys: Option<Arc<dyn WorkloadConfirmationKeySource>>| {
        let builder = ConnectorHttpGrantResolver::new(
            GrantMap(vec![(
                grant.clone(),
                grant_read_for(ConnectionGrantLifecycle::Activated, &grant, terms),
            )]),
            vec![proxy_binding()],
            ConfirmationKeyring::new(vec![attested_key(99)]).expect("session keyring"),
        )
        .expect("resolver")
        .with_tenant(TENANT)
        .with_clock(Arc::new(FixedClock(1_000)));
        match keys {
            Some(keys) => builder.with_workload_keys(keys),
            None => builder,
        }
    };
    let keys = Arc::new(WorkloadKeys {
        principal: workload_principal(),
        keys: vec![key.clone()],
    });

    let mut wrong_purpose = workload_terms(&grant, &key);
    let Some(connection_grant_terms::Holder::Workload(holder)) = wrong_purpose.holder.as_mut() else {
        panic!("workload holder");
    };
    holder.purpose = WorkloadPurpose::Unspecified.into();
    assert_eq!(
        resolver(wrong_purpose, Some(keys.clone()))
            .resolve(&workload_request_context(&grant))
            .await
            .unwrap_err(),
        HttpGrantError::PurposeMismatch
    );

    let mut wrong_account = workload_request_context(&grant);
    wrong_account.provider_account = MessageField::some(provider_account("T999"));
    assert_eq!(
        resolver(workload_terms(&grant, &key), Some(keys.clone()))
            .resolve(&wrong_account)
            .await
            .unwrap_err(),
        HttpGrantError::ProviderAccountMismatch
    );

    let mut missing_import = workload_request_context(&grant);
    missing_import.file_import_id = MessageField::none();
    assert_eq!(
        resolver(workload_terms(&grant, &key), Some(keys.clone()))
            .resolve(&missing_import)
            .await
            .unwrap_err(),
        HttpGrantError::FileImportRequired
    );

    let mut non_files = workload_terms(&grant, &key);
    let Some(connection_grant_terms::Holder::Workload(holder)) = non_files.holder.as_mut() else {
        panic!("workload holder");
    };
    let principal = holder.principal.as_option_mut().expect("principal");
    principal.role = WorkloadRole::Agent.into();
    principal.application_id = Some("agent-1".to_owned());
    assert_eq!(
        resolver(non_files, Some(keys))
            .resolve(&workload_request_context(&grant))
            .await
            .unwrap_err(),
        HttpGrantError::UnsupportedHolder
    );

    assert_eq!(
        resolver(workload_terms(&grant, &key), None)
            .resolve(&workload_request_context(&grant))
            .await
            .unwrap_err(),
        HttpGrantError::WorkloadKeyAuthorityUnavailable
    );
}

#[tokio::test]
async fn admits_a_workload_grant_and_audits_the_signed_file_attribution() {
    let grant = workload_grant_ref("grant-workload");
    let audit = FakeAudit::default();
    let adapter = adapter(
        FakeGrants(Ok(grant_read_for(
            ConnectionGrantLifecycle::Activated,
            &grant,
            workload_terms(&grant, &attested_key(31)),
        ))),
        FakePermits(Ok(workload_permit_read(Some(workload_permit_policy())))),
        FakeConnections(Ok(Some(live_connection()))),
        audit.clone(),
    );
    let binding = AdmittedHttpBinding::new_file_import(proxy_binding(), grant.clone(), 1)
        .expect("binding")
        .with_grant_expiry(2_000);
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref = ProxyBindingRef {
        grant_ref: MessageField::some(grant.clone()),
        binding_id: MessageField::some(ProxyBindingId {
            value: BINDING_ID.to_owned(),
        }),
    };
    let file_import = file_import_id();
    let account = provider_account("T123");
    let context = context_with(
        &binding,
        &invocation,
        &binding_ref,
        "GET",
        "https://relay.example.invalid/v1/connection-proxy/issues",
    )
    .with_file_import_id(&file_import)
    .with_provider_account(&account);

    let admission = adapter.admit(context).await.expect("workload admission");
    let workload = admission.workload_use().expect("workload use");
    assert_eq!(workload.grant_ref, grant);
    assert_eq!(workload.principal, workload_principal());
    assert_eq!(workload.purpose, WorkloadPurpose::FileImport);
    assert_eq!(workload.file_import_id, Some(file_import_id()));
    assert_eq!(workload.provider_account, Some(provider_account("T123")));
    let expected_principal = workload_principal();
    assert_eq!(
        admission.attribution().expect("attribution").principal().value.as_str(),
        expected_principal.spiffe_id.as_str()
    );

    let acceptance = adapter
        .record_acceptance(context, &admission)
        .await
        .expect("durable acceptance");
    let admitted = AdmittedInvocation::from_authorized(
        admission.authorized_use().clone(),
        admission.credential_use().clone(),
        invocation,
        admission.correlation_id().clone(),
        admission.purpose().clone(),
        acceptance,
    )
    .expect("acknowledged workload invocation");
    assert_eq!(admitted.workload_use(), Some(workload));
    assert!(admission.granted_use().is_none());
    assert!(admitted.granted_use().is_none());
    let facts = audit.facts.lock().unwrap();
    let (key, _, fact) = facts.first().expect("one audit fact");
    assert!(matches!(key.authorization(), AuditAuthorization::Workload(_)));
    let Some(connection_audit_fact::Authorization::Workload(audited)) = fact.authorization.as_ref() else {
        panic!("workload audit authorization");
    };
    assert_eq!(
        audited.as_ref(),
        &AuditWorkloadUse {
            grant_ref: MessageField::some(grant.clone()),
            principal: MessageField::some(workload_principal()),
            purpose: WorkloadPurpose::FileImport.into(),
            file_import_id: MessageField::some(file_import_id()),
            provider_account: MessageField::some(provider_account("T123")),
        }
    );
    assert_eq!(
        fact.principal.as_option().map(|principal| principal.value.as_str()),
        Some(expected_principal.spiffe_id.as_str())
    );
}

#[tokio::test]
async fn person_owned_workload_use_requires_an_exact_connection_delegation() {
    let grant = workload_grant_ref("grant-workload");
    let admit = |connection, permit_read, context_account: ProviderAccountRef| {
        let grant = grant.clone();
        async move {
            let adapter = adapter(
                FakeGrants(Ok(grant_read_for(
                    ConnectionGrantLifecycle::Activated,
                    &grant,
                    workload_terms(&grant, &attested_key(32)),
                ))),
                FakePermits(Ok(permit_read)),
                FakeConnections(Ok(Some(connection))),
                FakeAudit::default(),
            );
            let binding = AdmittedHttpBinding::new_file_import(proxy_binding(), grant.clone(), 1)
                .expect("binding")
                .with_grant_expiry(2_000);
            let invocation = InvocationId {
                value: "invocation-1".to_owned(),
            };
            let binding_ref = ProxyBindingRef {
                grant_ref: MessageField::some(grant),
                binding_id: MessageField::some(ProxyBindingId {
                    value: BINDING_ID.to_owned(),
                }),
            };
            let file_import_id = file_import_id();
            let context = context_with(
                &binding,
                &invocation,
                &binding_ref,
                "GET",
                "https://relay.example.invalid/v1/connection-proxy/issues",
            )
            .with_file_import_id(&file_import_id)
            .with_provider_account(&context_account);
            adapter.admit(context).await
        }
    };

    let delegation = admit(
        person_owned_connection(Some("person-1")),
        workload_permit_read(Some(workload_permit_policy())),
        provider_account("T123"),
    )
    .await
    .expect("owner delegated workload")
    .attribution()
    .and_then(|attribution| attribution.delegation().cloned())
    .expect("delegation");
    assert_eq!(delegation.owner.as_option().unwrap().value.as_str(), "person-1");
    assert_eq!(
        delegation
            .delegating_permit_ref
            .as_option()
            .and_then(|permit| permit.subject.as_option())
            .and_then(|subject| subject.subject.as_ref()),
        Some(&policy_subject::Subject::Workload(WorkloadRole::Files.into()))
    );

    assert_eq!(
        admit(
            person_owned_connection(None),
            workload_permit_read(Some(workload_permit_policy())),
            provider_account("T123"),
        )
        .await
        .unwrap_err(),
        IngressAdmissionError::NotPermitted
    );
    assert_eq!(
        admit(
            person_owned_connection(Some("person-1")),
            workload_permit_read(Some(under_project_permit_policy())),
            provider_account("T123"),
        )
        .await
        .unwrap_err(),
        IngressAdmissionError::NotPermitted
    );
    let mut no_purpose = workload_permit_policy();
    no_purpose.permitted[0].workload_purposes.clear();
    assert_eq!(
        admit(
            person_owned_connection(Some("person-1")),
            workload_permit_read(Some(no_purpose)),
            provider_account("T123"),
        )
        .await
        .unwrap_err(),
        IngressAdmissionError::NotPermitted
    );
    assert_eq!(
        admit(
            person_owned_connection(Some("person-1")),
            workload_permit_read(Some(workload_permit_policy())),
            provider_account("T999"),
        )
        .await
        .unwrap_err(),
        IngressAdmissionError::NotPermitted
    );

    let mut agent_terms = workload_terms(&grant, &attested_key(32));
    agent_terms.admitting_permit_ref = MessageField::some(permit_ref());
    let adapter = adapter(
        FakeGrants(Ok(grant_read_for(
            ConnectionGrantLifecycle::Activated,
            &grant,
            agent_terms,
        ))),
        FakePermits(Ok(permit_read(Some(permit_policy())))),
        FakeConnections(Ok(Some(person_owned_connection(Some("person-1"))))),
        FakeAudit::default(),
    );
    let binding = AdmittedHttpBinding::new_file_import(proxy_binding(), grant.clone(), 1)
        .expect("binding")
        .with_grant_expiry(2_000);
    let invocation = InvocationId {
        value: "invocation-1".to_owned(),
    };
    let binding_ref = ProxyBindingRef {
        grant_ref: MessageField::some(grant),
        binding_id: MessageField::some(ProxyBindingId {
            value: BINDING_ID.to_owned(),
        }),
    };
    let file_import_id = file_import_id();
    let provider_account = provider_account("T123");
    let context = context_with(
        &binding,
        &invocation,
        &binding_ref,
        "GET",
        "https://relay.example.invalid/v1/connection-proxy/issues",
    )
    .with_file_import_id(&file_import_id)
    .with_provider_account(&provider_account);
    assert_eq!(
        adapter.admit(context).await.unwrap_err(),
        IngressAdmissionError::NotPermitted
    );
}

#[test]
fn admission_event_id_uses_the_full_invocation_identity() {
    let key = RelayInvocationKey::new(TENANT, GRANT_PROJECT, GRANT_ID, "invocation-1").expect("key");
    assert!(key.acceptance_event_id().starts_with("connection-proxy-audit-v1/"));
    assert_eq!(
        key.acceptance_event_id(),
        relay_audit_event_id(
            TENANT,
            GRANT_PROJECT,
            GRANT_ID,
            "invocation-1",
            AuditEventKind::Acceptance
        )
        .expect("relay event id")
    );
    assert_ne!(
        key.acceptance_event_id(),
        RelayInvocationKey::new(TENANT, GRANT_PROJECT, GRANT_ID, "invocation-2")
            .expect("key")
            .acceptance_event_id()
    );
}
#[tokio::test]
async fn connector_binding_source_reads_through_the_protected_runtime() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let mut config = protected_relay_stream_config("CONNECTOR_EVENTS", "catalog").expect("config");
    config.subjects = vec!["catalog.>".to_owned(), "apps.>".to_owned(), "connections.>".to_owned()];
    let events = js.create_stream(config).await.expect("events stream");
    let snapshots = js
        .create_key_value(kv::Config {
            bucket: "snapshots".to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshots");
    let projections = js
        .create_key_value(kv::Config {
            bucket: "projections".to_owned(),
            ..Default::default()
        })
        .await
        .expect("projections");
    let runtime =
        ConnectorRuntime::new(js, events, snapshots, projections, "catalog", "apps", "connections").expect("runtime");
    let source = ConnectorBindingSource::new(runtime);

    assert!(source.load(&connection_ref()).await.expect("protected read").is_none());
}
