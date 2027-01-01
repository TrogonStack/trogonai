use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};

use buffa::MessageField;
use trogon_credential_domain::{CredentialOwnerId, CredentialVersion};
use trogon_secret_store::{TokenSetId, TokenSetLocator, TokenSetRef};
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionId, ConnectionOwner, ConnectionRef, ConnectorId, ConnectorReleaseId,
    ConnectorReleaseParent, ConnectorReleaseRef, CredentialBinding, CredentialOperationId, CredentialRoleName, Digest,
    ProjectResourceParent, ProviderAppId, ProviderAppParent, ProviderAppRef, ProviderSubjectKind,
    credential_resource_parent,
};
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, ConnectorReleaseStanding, CredentialRoleDefinition, CredentialRoleKind,
};
use trogonai_connections_proto::connections::v1alpha1::{
    Authentication, AuthorizationRecord, ConnectionConfiguration, ConnectionLifecycle, authentication,
};
use trogonai_connections_proto::provider_apps::v1alpha1::ProviderAppLifecycle;
use trogonai_credential_broker_proto::custody::v1alpha1::CustodyOperationRef;
use trogonai_credential_broker_proto::v1alpha1::{
    AcquisitionEvidence, AcquisitionId, AcquisitionMethod, AcquisitionPurpose, AcquisitionRecipient, AcquisitionRef,
    ClientCredentialsAcquisition, ReplaceRejectedAccess, StoredOAuthGrant, acquisition_method, acquisition_purpose,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::state::v1alpha1::{Credential, State, UnsettledRefresh, state};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialConnectionSubject, CredentialKind, CredentialLifecycle, CredentialPurpose, CredentialSubject,
    RefreshTrigger, TokenBundle, credential_subject,
};

use crate::broker::admission::{
    AdmissionError, AppObservation, ConnectionHistory, ConnectionObservation, ReleaseObservation,
};
use crate::broker::ports::CustodyMaterialRequest;
use crate::broker_credential_history::{
    CredentialHistoryRead, CredentialHistorySnapshot, CredentialHistoryState, RefreshAdmission,
};
use crate::broker_material::{BindingError, CredentialBindingSource};
use crate::stage_custody::live_secret_ref_for_connection;

use super::*;
use crate::broker_material::RefreshDispatch;
use std::time::{Duration, UNIX_EPOCH};

fn tenant() -> NodeId {
    NodeId {
        value: "tenant-node".to_owned(),
    }
}

fn project_parent() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "custody".to_owned(),
        }),
    }
}

fn credential_parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project_parent()))),
    }
}

fn role() -> CredentialRoleName {
    CredentialRoleName {
        value: "oauth".to_owned(),
    }
}

fn secret_ref() -> SecretRef {
    live_secret_ref_for_connection(
        &project_parent(),
        &ConnectionId {
            value: "connection-1".to_owned(),
        },
    )
}

fn release_ref() -> ConnectorReleaseRef {
    ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "release-1".to_owned(),
        }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![1; 32],
        }),
        resource_parent: MessageField::some(ConnectorReleaseParent {
            connector_id: MessageField::some(ConnectorId {
                value: "linear".to_owned(),
            }),
        }),
    }
}

fn app_ref() -> ProviderAppRef {
    ProviderAppRef {
        provider_app_id: MessageField::some(ProviderAppId {
            value: "app-1".to_owned(),
        }),
        resource_parent: MessageField::some(ProviderAppParent {
            scope: Some(
                trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::provider_app_parent::Scope::Project(Box::new(
                    project_parent(),
                )),
            ),
        }),
    }
}

fn connection_ref() -> ConnectionRef {
    ConnectionRef {
        connection_id: MessageField::some(ConnectionId {
            value: "connection-1".to_owned(),
        }),
        configuration_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![2; 32],
        }),
        connector_release_ref: MessageField::some(release_ref()),
        resource_parent: MessageField::some(project_parent()),
    }
}

fn binding() -> CredentialBinding {
    CredentialBinding {
        role: MessageField::some(role()),
        secret_ref: MessageField::some(secret_ref()),
        binding_generation: 1,
        borrowed: false,
    }
}

fn connection() -> ConnectionObservation {
    ConnectionObservation {
        connection_ref: connection_ref(),
        configuration_digest: connection_ref()
            .configuration_digest
            .as_option()
            .cloned()
            .unwrap_or_default(),
        configuration: ConnectionConfiguration {
            contract_version: "1".to_owned(),
            connector_release_ref: MessageField::some(release_ref()),
            provider_app_ref: MessageField::some(app_ref()),
            actor_subject_kind: ProviderSubjectKind::App.into(),
            requested_scopes: Vec::new(),
            authentication: MessageField::some(Authentication {
                method: Some(authentication::Method::OauthAuthorizationGrant(Box::default())),
            }),
        },
        authorization: AuthorizationRecord {
            bindings: vec![binding()],
            authorization_generation: 1,
            ..Default::default()
        },
        owner: ConnectionOwner::default(),
        provider_app_ref: Some(app_ref()),
        lifecycle: ConnectionLifecycle::Active,
        mcp_endpoint_origins: Vec::new(),
        acknowledged_egress_hosts: Vec::new(),
        stream_revision: 1,
    }
}

fn release() -> ReleaseObservation {
    ReleaseObservation {
        release_ref: release_ref(),
        standing: ConnectorReleaseStanding::Published,
        definition: ConnectorDefinition {
            authentication_methods: vec![AuthenticationMethod::OauthAuthorizationCode.into()],
            credential_roles: vec![CredentialRoleDefinition {
                role: MessageField::some(role()),
                kind: CredentialRoleKind::OauthTokenSet.into(),
                authentication_method: AuthenticationMethod::OauthAuthorizationCode.into(),
            }],
            ..Default::default()
        },
        stream_revision: 1,
    }
}

fn app() -> AppObservation {
    AppObservation {
        app_ref: app_ref(),
        lifecycle: ProviderAppLifecycle::Active,
        stream_revision: 1,
    }
}

fn subject() -> CredentialSubject {
    CredentialSubject {
        subject: Some(credential_subject::Subject::ConnectionRef(Box::new(
            CredentialConnectionSubject {
                resource_parent: MessageField::some(project_parent()),
                connection_id: MessageField::some(ConnectionId {
                    value: "connection-1".to_owned(),
                }),
            },
        ))),
    }
}

fn credential() -> OAuthCredentialState {
    let version = SecretVersionRef {
        secret: MessageField::some(secret_ref()),
        version: 3,
    };
    OAuthCredentialState {
        secret_ref: secret_ref(),
        kind: CredentialKind::OauthTokenSet,
        purpose: CredentialPurpose::Live,
        lifecycle: CredentialLifecycle::Active,
        current_version: version.clone(),
        bundle_version: Some(version),
        subject: subject(),
        resource_parent: credential_parent(),
        bundle_generation: 1,
        last_fence: 2,
        unsettled_refresh: None,
    }
}

fn store_ref(version: u64) -> TokenSetRef {
    TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("custody").expect("owner"),
            TokenSetId::new(secret_ref().id).expect("token-set id"),
        ),
        CredentialVersion::new(version).expect("version"),
    )
}

fn acceptance() -> AcquisitionEvidence {
    AcquisitionEvidence {
        connection_ref: MessageField::some(connection_ref()),
        credential_role: MessageField::some(role()),
        recipient: MessageField::some(AcquisitionRecipient::default()),
        request_digest: MessageField::some(Digest::default()),
        authorization_generation: 1,
        correlation_id: MessageField::some(AuditCorrelationId {
            value: "audit-1".to_owned(),
        }),
        purpose: MessageField::some(AcquisitionPurpose {
            purpose: Some(acquisition_purpose::Purpose::Initial(Box::default())),
        }),
        method: MessageField::some(AcquisitionMethod {
            method: Some(acquisition_method::Method::StoredOauth(Box::new(StoredOAuthGrant {
                provider_app_ref: MessageField::some(app_ref()),
            }))),
        }),
        ..Default::default()
    }
}

fn request() -> CustodyMaterialRequest {
    CustodyMaterialRequest {
        operation: CustodyOperationRef {
            acquisition_ref: MessageField::some(AcquisitionRef {
                tenant_id: MessageField::some(tenant()),
                resource_parent: MessageField::default(),
                acquisition_id: MessageField::default(),
            }),
            credential_operation_id: MessageField::some(CredentialOperationId {
                value: "custody-op".to_owned(),
            }),
        },
        acceptance: acceptance(),
        credential_generation: 1,
        correlation_id: AuditCorrelationId {
            value: "audit-1".to_owned(),
        },
    }
}

#[derive(Clone)]
struct Sequence<T> {
    values: Arc<Mutex<Vec<T>>>,
    calls: Arc<Mutex<usize>>,
}

impl<T: Clone> Sequence<T> {
    fn new(value: T) -> Self {
        Self {
            values: Arc::new(Mutex::new(vec![value])),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn push(&self, value: T) {
        self.values.lock().unwrap_or_else(PoisonError::into_inner).push(value);
    }

    fn get(&self) -> T {
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        let index = *calls;
        *calls += 1;
        let values = self.values.lock().unwrap_or_else(PoisonError::into_inner);
        values
            .get(index)
            .or_else(|| values.last())
            .expect("at least one value")
            .clone()
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Clone)]
struct FakeConnections {
    connection: Sequence<Result<ConnectionObservation, AdmissionError>>,
    release: Sequence<Result<ReleaseObservation, AdmissionError>>,
    app: Sequence<Result<AppObservation, AdmissionError>>,
}

impl FakeConnections {
    fn new() -> Self {
        Self {
            connection: Sequence::new(Ok(connection())),
            release: Sequence::new(Ok(release())),
            app: Sequence::new(Ok(app())),
        }
    }
}

impl ConnectionHistory for FakeConnections {
    async fn connection(&self, _reference: &ConnectionRef) -> Result<ConnectionObservation, AdmissionError> {
        self.connection.get()
    }

    async fn release(&self, _reference: &ConnectorReleaseRef) -> Result<ReleaseObservation, AdmissionError> {
        self.release.get()
    }

    async fn app(&self, _reference: &ProviderAppRef) -> Result<AppObservation, AdmissionError> {
        self.app.get()
    }
}

#[derive(Clone)]
struct FakeCredentials {
    credential: Sequence<Result<Option<OAuthCredentialState>, Infallible>>,
}

impl FakeCredentials {
    fn new() -> Self {
        Self {
            credential: Sequence::new(Ok(Some(credential()))),
        }
    }
}

impl OAuthCredentialStateSource for FakeCredentials {
    type Error = Infallible;

    async fn load(
        &self,
        parent: &CredentialResourceParent,
        _secret_ref: &SecretRef,
    ) -> Result<Option<OAuthCredentialState>, Self::Error> {
        assert_eq!(*parent, credential_parent());
        self.credential.get()
    }
}

#[derive(Clone)]
struct FakeStoreRefs {
    reference: Sequence<Result<TokenSetRef, Infallible>>,
    requests: Arc<Mutex<Vec<TenantBoundSecretVersion>>>,
}

impl FakeStoreRefs {
    fn new() -> Self {
        Self {
            reference: Sequence::new(Ok(store_ref(3))),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn returning(reference: TokenSetRef) -> Self {
        Self {
            reference: Sequence::new(Ok(reference)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<TenantBoundSecretVersion> {
        self.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl OAuthStoreRefSource for FakeStoreRefs {
    type Error = Infallible;

    async fn resolve(&self, request: &TenantBoundSecretVersion) -> Result<TokenSetRef, Self::Error> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        self.reference.get()
    }
}

fn select(
    connections: FakeConnections,
    credentials: FakeCredentials,
    store_refs: FakeStoreRefs,
) -> Result<SelectedCredential, BindingError> {
    let bindings = AuthoritativeOAuthBindings::new(connections, credentials, store_refs);
    futures::executor::block_on(bindings.select(&request()))
}

fn select_connection(connection: ConnectionObservation) -> Result<SelectedCredential, BindingError> {
    let connections = FakeConnections {
        connection: Sequence::new(Ok(connection)),
        ..FakeConnections::new()
    };
    select(connections, FakeCredentials::new(), FakeStoreRefs::new())
}

fn select_credential(credential: OAuthCredentialState) -> Result<SelectedCredential, BindingError> {
    let credentials = FakeCredentials {
        credential: Sequence::new(Ok(Some(credential))),
    };
    select(FakeConnections::new(), credentials, FakeStoreRefs::new())
}

#[test]
fn selects_the_live_oauth_role_binding_and_tenant_bound_store_version() {
    let connections = FakeConnections::new();
    let credentials = FakeCredentials::new();
    let store_refs = FakeStoreRefs::new();
    let selected = select(connections.clone(), credentials, store_refs.clone()).expect("selected");

    assert_eq!(selected.secret_ref, secret_ref());
    assert_eq!(selected.store_ref, store_ref(3));
    assert_eq!(selected.binding, binding());
    assert_eq!(selected.lifecycle, CredentialLifecycle::Active);
    assert_eq!(selected.bundle_generation, 1);
    assert_eq!(selected.last_fence, 2);
    assert!(!selected.unsettled_refresh);
    assert_eq!(selected.seal_binding.tenant_id, tenant());
    assert_eq!(selected.seal_binding.secret_ref, secret_ref());
    assert_eq!(selected.seal_binding.purpose, CredentialPurpose::Live);
    assert_eq!(selected.seal_binding.bundle_generation, 1);
    assert_eq!(connections.connection.calls(), 2);
    assert_eq!(
        store_refs.requests(),
        vec![TenantBoundSecretVersion {
            tenant_id: tenant(),
            resource_parent: credential_parent(),
            secret_version: SecretVersionRef {
                secret: MessageField::some(secret_ref()),
                version: 3,
            },
        }]
    );
}

struct FakeHistory {
    snapshot: CredentialHistorySnapshot,
}

impl CredentialHistoryRead for FakeHistory {
    type Error = Infallible;

    async fn load(&self, _secret_ref: &SecretRef) -> Result<CredentialHistorySnapshot, Self::Error> {
        Ok(self.snapshot.clone())
    }

    async fn admit_refresh(&self, _secret_ref: &SecretRef) -> Result<RefreshAdmission, Self::Error> {
        unreachable!("binding does not admit refresh")
    }
}

#[test]
fn the_credential_history_adapter_preserves_the_immutable_version_and_single_flight_facts() {
    let version = SecretVersionRef {
        secret: MessageField::some(secret_ref()),
        version: 3,
    };
    let credential = Credential {
        secret_ref: MessageField::some(secret_ref()),
        kind: CredentialKind::OauthTokenSet.into(),
        purpose: CredentialPurpose::Live.into(),
        lifecycle: CredentialLifecycle::Active.into(),
        current_version: MessageField::some(version.clone()),
        bundle: MessageField::some(TokenBundle {
            secret_version_ref: MessageField::some(version.clone()),
            ..Default::default()
        }),
        subject: MessageField::some(subject()),
        resource_parent: MessageField::some(credential_parent()),
        bundle_generation: Some(7),
        last_fence: Some(4),
        unsettled_refresh: MessageField::some(UnsettledRefresh {
            operation_id: MessageField::some(CredentialOperationId {
                value: "refresh-1".to_owned(),
            }),
            expected_bundle_generation: 7,
            fence: 5,
            trigger: RefreshTrigger::OnDemand.into(),
            outcome_unknown: true,
            sender_expires_at: MessageField::default(),
        }),
        ..Default::default()
    };
    let history = CredentialHistoryOAuthState::new(FakeHistory {
        snapshot: CredentialHistorySnapshot {
            state: CredentialHistoryState(State {
                state: Some(state::State::Present(Box::new(credential))),
            }),
            revision: None,
            stream_id: "credential-stream".to_owned(),
        },
    });

    let loaded = futures::executor::block_on(history.load(&credential_parent(), &secret_ref()))
        .expect("history")
        .expect("credential");
    assert_eq!(loaded.current_version, version);
    assert_eq!(loaded.bundle_version, Some(version));
    assert_eq!(loaded.bundle_generation, 7);
    assert_eq!(loaded.last_fence, 4);
    assert_eq!(
        loaded.unsettled_refresh,
        Some(UnsettledRefreshFacts {
            operation_id: "refresh-1".to_owned(),
            expected_bundle_generation: 7,
            fence: 5,
            outcome_unknown: true,
            sender_expires_at: None,
        })
    );
}

#[test]
fn a_credential_mismatch_is_denied_before_the_store_resolver_is_called() {
    let mut wrong = credential();
    wrong.kind = CredentialKind::ClientSecret;
    let credentials = FakeCredentials {
        credential: Sequence::new(Ok(Some(wrong))),
    };
    let store_refs = FakeStoreRefs::new();

    assert_eq!(
        select(FakeConnections::new(), credentials, store_refs.clone()).unwrap_err(),
        BindingError::Denied
    );
    assert_eq!(store_refs.reference.calls(), 0);
}

#[test]
fn a_connection_generation_change_across_the_resolver_await_is_stale() {
    let connections = FakeConnections::new();
    let mut changed = connection();
    changed.authorization.authorization_generation = 2;
    connections.connection.push(Ok(changed));
    let store_refs = FakeStoreRefs::new();

    assert_eq!(
        select(connections, FakeCredentials::new(), store_refs.clone()).unwrap_err(),
        BindingError::Stale
    );
    assert_eq!(store_refs.reference.calls(), 1);
}

#[test]
fn a_credential_generation_change_across_the_resolver_await_is_stale() {
    let credentials = FakeCredentials::new();
    let mut changed = credential();
    changed.bundle_generation = 2;
    credentials.credential.push(Ok(Some(changed)));
    let store_refs = FakeStoreRefs::new();

    assert_eq!(
        select(FakeConnections::new(), credentials, store_refs.clone()).unwrap_err(),
        BindingError::Stale
    );
    assert_eq!(store_refs.reference.calls(), 1);
}

#[test]
fn a_refresh_replacement_must_be_newer_than_the_rejected_generation() {
    let mut replacement = request();
    replacement.credential_generation = 2;
    replacement.acceptance.purpose = MessageField::some(AcquisitionPurpose {
        purpose: Some(acquisition_purpose::Purpose::Replacement(Box::new(
            ReplaceRejectedAccess {
                original_acquisition_ref: MessageField::some(AcquisitionRef {
                    tenant_id: MessageField::some(tenant()),
                    resource_parent: MessageField::default(),
                    acquisition_id: MessageField::some(AcquisitionId { sha256: vec![1; 32] }),
                }),
                rejected_credential_generation: 1,
            },
        ))),
    });
    let mut current = credential();
    current.bundle_generation = 2;
    let credentials = FakeCredentials {
        credential: Sequence::new(Ok(Some(current))),
    };
    let bindings = AuthoritativeOAuthBindings::new(
        FakeConnections::new(),
        credentials,
        FakeStoreRefs::returning(store_ref(3)),
    );
    let selected = futures::executor::block_on(bindings.select(&replacement)).expect("selected");
    assert_eq!(selected.bundle_generation, 2);

    let mut stale = replacement;
    stale.credential_generation = 1;
    let credentials = FakeCredentials::new();
    let bindings = AuthoritativeOAuthBindings::new(
        FakeConnections::new(),
        credentials,
        FakeStoreRefs::returning(store_ref(3)),
    );
    assert_eq!(
        futures::executor::block_on(bindings.select(&stale)).unwrap_err(),
        BindingError::Stale
    );
}

#[test]
fn a_non_oauth_acquisition_method_is_denied_before_any_authority_read() {
    let mut request = request();
    request.acceptance.method = MessageField::some(AcquisitionMethod {
        method: Some(acquisition_method::Method::ClientCredentials(Box::new(
            ClientCredentialsAcquisition {
                provider_app_ref: MessageField::some(app_ref()),
            },
        ))),
    });
    let connections = FakeConnections::new();
    let credentials = FakeCredentials::new();
    let store_refs = FakeStoreRefs::new();
    let bindings = AuthoritativeOAuthBindings::new(connections.clone(), credentials.clone(), store_refs.clone());

    assert_eq!(
        futures::executor::block_on(bindings.select(&request)).unwrap_err(),
        BindingError::Denied
    );
    assert_eq!(connections.connection.calls(), 0);
    assert_eq!(credentials.credential.calls(), 0);
    assert!(store_refs.requests().is_empty());
}

type ConnectionCase = (fn(&mut ConnectionObservation), BindingError);

#[test]
fn connection_identity_configuration_and_role_binding_mismatches_fail_closed() {
    let cases: [ConnectionCase; 13] = [
        (
            |connection| {
                connection.connection_ref.connection_id = MessageField::some(ConnectionId {
                    value: "other".to_owned(),
                });
            },
            BindingError::Denied,
        ),
        (
            |connection| {
                connection.configuration_digest = Digest {
                    algorithm: "sha256".to_owned(),
                    value: vec![9; 32],
                };
            },
            BindingError::Denied,
        ),
        (
            |connection| connection.lifecycle = ConnectionLifecycle::Degraded,
            BindingError::Denied,
        ),
        (|connection| connection.provider_app_ref = None, BindingError::Denied),
        (
            |connection| connection.authorization.authorization_generation = 2,
            BindingError::Stale,
        ),
        (
            |connection| {
                connection.configuration.authentication = MessageField::some(Authentication {
                    method: Some(authentication::Method::ApiCredential(Box::default())),
                });
            },
            BindingError::Denied,
        ),
        (
            |connection| connection.authorization.bindings.clear(),
            BindingError::Denied,
        ),
        (
            |connection| connection.authorization.bindings.push(binding()),
            BindingError::Denied,
        ),
        (
            |connection| connection.authorization.bindings[0].binding_generation = 0,
            BindingError::Denied,
        ),
        (
            |connection| connection.authorization.bindings[0].borrowed = true,
            BindingError::Denied,
        ),
        (
            |connection| {
                connection.authorization.bindings[0].secret_ref = MessageField::some(SecretRef {
                    id: "not-valid".to_owned(),
                });
            },
            BindingError::Denied,
        ),
        (
            |connection| {
                let mut other = binding();
                other.role = MessageField::some(CredentialRoleName {
                    value: "other".to_owned(),
                });
                other.secret_ref = MessageField::some(SecretRef { id: "a".repeat(43) });
                connection.authorization.bindings.push(other);
            },
            BindingError::Denied,
        ),
        (
            |connection| connection.authorization.bindings[0].secret_ref = MessageField::default(),
            BindingError::Denied,
        ),
    ];

    for (mutate, expected) in cases {
        let mut connection = connection();
        mutate(&mut connection);
        assert_eq!(select_connection(connection).unwrap_err(), expected);
    }
}

#[test]
fn release_and_provider_app_standing_are_required() {
    let mut blocked = release();
    blocked.standing = ConnectorReleaseStanding::Blocked;
    let connections = FakeConnections {
        release: Sequence::new(Ok(blocked)),
        ..FakeConnections::new()
    };
    assert_eq!(
        select(connections, FakeCredentials::new(), FakeStoreRefs::new()).unwrap_err(),
        BindingError::Denied
    );

    let mut wrong_role = release();
    wrong_role.definition.credential_roles[0].kind = CredentialRoleKind::ApiKey.into();
    let connections = FakeConnections {
        release: Sequence::new(Ok(wrong_role)),
        ..FakeConnections::new()
    };
    assert_eq!(
        select(connections, FakeCredentials::new(), FakeStoreRefs::new()).unwrap_err(),
        BindingError::Denied
    );

    let mut disabled = app();
    disabled.lifecycle = ProviderAppLifecycle::Disabled;
    let connections = FakeConnections {
        app: Sequence::new(Ok(disabled)),
        ..FakeConnections::new()
    };
    assert_eq!(
        select(connections, FakeCredentials::new(), FakeStoreRefs::new()).unwrap_err(),
        BindingError::Denied
    );
}

type CredentialCase = (fn(&mut OAuthCredentialState), BindingError);

#[test]
fn protected_credential_mismatches_are_denied_or_stale() {
    let cases: [CredentialCase; 12] = [
        (
            |credential| {
                credential.secret_ref = SecretRef { id: "b".repeat(43) };
            },
            BindingError::Denied,
        ),
        (
            |credential| credential.kind = CredentialKind::ClientSecret,
            BindingError::Denied,
        ),
        (
            |credential| credential.purpose = CredentialPurpose::Staged,
            BindingError::Denied,
        ),
        (
            |credential| credential.lifecycle = CredentialLifecycle::Revoked,
            BindingError::Denied,
        ),
        (
            |credential| {
                credential.current_version.secret = MessageField::some(SecretRef { id: "b".repeat(43) });
            },
            BindingError::Denied,
        ),
        (
            |credential| credential.current_version.version = 0,
            BindingError::Denied,
        ),
        (|credential| credential.bundle_version = None, BindingError::Denied),
        (
            |credential| {
                credential.bundle_version = Some(SecretVersionRef {
                    secret: MessageField::some(SecretRef { id: "b".repeat(43) }),
                    version: 3,
                });
            },
            BindingError::Denied,
        ),
        (
            |credential| {
                credential.resource_parent = CredentialResourceParent {
                    scope: Some(credential_resource_parent::Scope::Project(Box::new(
                        ProjectResourceParent {
                            project_id: MessageField::some(ProjectId {
                                value: "other".to_owned(),
                            }),
                        },
                    ))),
                };
            },
            BindingError::Denied,
        ),
        (
            |credential| credential.subject = CredentialSubject::default(),
            BindingError::Denied,
        ),
        (|credential| credential.bundle_generation = 0, BindingError::Stale),
        (|credential| credential.bundle_generation = 2, BindingError::Stale),
    ];

    for (mutate, expected) in cases {
        let mut credential = credential();
        mutate(&mut credential);
        assert_eq!(select_credential(credential).unwrap_err(), expected);
    }
}

#[test]
fn an_unusable_live_token_set_is_selected_for_the_reconnect_decision() {
    let mut credential = credential();
    credential.lifecycle = CredentialLifecycle::Unusable;
    let selected = select_credential(credential).expect("selected");
    assert_eq!(selected.lifecycle, CredentialLifecycle::Unusable);
}

#[test]
fn an_unsettled_refresh_is_selected_for_the_single_flight_decision() {
    let mut credential = credential();
    credential.last_fence = 3;
    credential.unsettled_refresh = Some(UnsettledRefreshFacts {
        operation_id: "refresh-1".to_owned(),
        expected_bundle_generation: 1,
        fence: 3,
        outcome_unknown: false,
        sender_expires_at: None,
    });
    let selected = select_credential(credential).expect("selected");
    assert!(selected.unsettled_refresh);
    assert_eq!(selected.last_fence, 3);
}

#[cfg(feature = "connector-authority")]
#[test]
fn key_policy_allows_only_the_acknowledged_sender_to_recheck_the_unsettled_version() {
    let dispatch = RefreshDispatch {
        secret_ref: secret_ref(),
        operation_id: CredentialOperationId {
            value: "refresh-1".to_owned(),
        },
        expected_bundle_generation: 1,
        fence: 3,
        trigger: RefreshTrigger::OnDemand,
        sender_expires_at: UNIX_EPOCH + Duration::from_secs(30),
    };
    let mut credential = credential();
    credential.last_fence = dispatch.fence;
    let unsettled = UnsettledRefreshFacts {
        operation_id: dispatch.operation_id.value.clone(),
        expected_bundle_generation: dispatch.expected_bundle_generation,
        fence: dispatch.fence,
        outcome_unknown: false,
        sender_expires_at: Some(dispatch.sender_expires_at),
    };
    credential.unsettled_refresh = Some(unsettled.clone());
    let source = |credential| {
        AuthoritativeOAuthBindings::new(
            FakeConnections::new(),
            FakeCredentials {
                credential: Sequence::new(Ok(Some(credential))),
            },
            FakeStoreRefs::new(),
        )
    };
    let bindings = source(credential.clone());
    let original = store_ref(3);
    let acknowledged = DurableRefreshDispatch::from_durable_append(dispatch.clone());
    let request = request();
    assert_eq!(
        futures::executor::block_on(bindings.select_for_key_policy(&request, None)).unwrap_err(),
        BindingError::Denied
    );
    let selected =
        futures::executor::block_on(bindings.select_for_key_policy(&request, Some((&acknowledged, &original))))
            .expect("exact acknowledged sender retains eligibility");
    assert_eq!(selected.store_ref, original);

    let other = DurableRefreshDispatch::from_durable_append(RefreshDispatch {
        operation_id: CredentialOperationId {
            value: "different-refresh".to_owned(),
        },
        ..dispatch
    });
    for (sender, version) in [(&other, original.clone()), (&acknowledged, store_ref(4))] {
        assert_eq!(
            futures::executor::block_on(bindings.select_for_key_policy(&request, Some((sender, &version))))
                .unwrap_err(),
            BindingError::Denied
        );
    }
    credential.unsettled_refresh = Some(UnsettledRefreshFacts {
        outcome_unknown: true,
        ..unsettled
    });
    assert_eq!(
        futures::executor::block_on(
            source(credential).select_for_key_policy(&request, Some((&acknowledged, &original))),
        )
        .unwrap_err(),
        BindingError::Denied
    );
}

#[test]
fn a_resealed_current_version_does_not_change_the_bundle_version() {
    let mut credential = credential();
    credential.current_version.version = 4;
    let bindings = AuthoritativeOAuthBindings::new(
        FakeConnections::new(),
        FakeCredentials {
            credential: Sequence::new(Ok(Some(credential))),
        },
        FakeStoreRefs::returning(store_ref(4)),
    );
    let selected = futures::executor::block_on(bindings.select(&request())).expect("selected");
    assert_eq!(selected.store_ref, store_ref(4));
    assert_eq!(selected.bundle_generation, 1);
}

#[test]
fn a_store_reference_for_another_version_is_denied() {
    let store_refs = FakeStoreRefs::returning(store_ref(4));
    assert_eq!(
        select(FakeConnections::new(), FakeCredentials::new(), store_refs).unwrap_err(),
        BindingError::Denied
    );
}

#[test]
fn a_store_reference_for_another_secret_is_denied() {
    let other = TokenSetRef::new(
        TokenSetLocator::live(
            CredentialOwnerId::new("custody").expect("owner"),
            TokenSetId::new("b".repeat(43)).expect("token-set id"),
        ),
        CredentialVersion::new(3).expect("version"),
    );
    assert_eq!(
        select(
            FakeConnections::new(),
            FakeCredentials::new(),
            FakeStoreRefs::returning(other),
        )
        .unwrap_err(),
        BindingError::Denied
    );
}

#[test]
fn a_staged_store_reference_is_denied() {
    let staged = TokenSetRef::new(
        TokenSetLocator::staged(
            CredentialOwnerId::new("custody").expect("owner"),
            TokenSetId::new("attempt-1").expect("token-set id"),
        ),
        CredentialVersion::new(3).expect("version"),
    );
    assert_eq!(
        select(
            FakeConnections::new(),
            FakeCredentials::new(),
            FakeStoreRefs::returning(staged),
        )
        .unwrap_err(),
        BindingError::Denied
    );
}

#[test]
fn missing_tenant_bound_store_authority_fails_closed() {
    let bindings = AuthoritativeOAuthBindings::new(FakeConnections::new(), FakeCredentials::new(), UnavailableFacts);
    assert_eq!(
        futures::executor::block_on(bindings.select(&request())).unwrap_err(),
        BindingError::Unavailable
    );
}

#[test]
fn a_release_definition_change_across_the_resolver_await_is_stale() {
    let connections = FakeConnections::new();
    let mut changed = release();
    changed.definition.egress_hosts.push(
        trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::EgressHost {
            host: "other.example.invalid".to_owned(),
            port: 443,
        },
    );
    connections.release.push(Ok(changed));

    assert_eq!(
        select(connections, FakeCredentials::new(), FakeStoreRefs::new()).unwrap_err(),
        BindingError::Stale
    );
}

#[test]
fn a_metadata_only_stream_revision_does_not_change_the_binding() {
    let connections = FakeConnections::new();
    let mut changed = connection();
    changed.stream_revision = 99;
    connections.connection.push(Ok(changed));

    let selected = select(connections, FakeCredentials::new(), FakeStoreRefs::new()).expect("selected");
    assert_eq!(selected.secret_ref, secret_ref());
}
