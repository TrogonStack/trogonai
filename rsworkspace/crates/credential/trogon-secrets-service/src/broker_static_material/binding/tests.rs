use std::convert::Infallible;
use std::sync::{Arc, Mutex, PoisonError};

use buffa::MessageField;
use trogon_credential_domain::{
    CredentialIdentity, CredentialKind as StoreCredentialKind, CredentialOwnerId, CredentialRef, CredentialScope,
    CredentialVersion, SourceKind,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ConnectionRef, CredentialBinding, CredentialResourceParent, CredentialRoleName, Digest,
    ProjectResourceParent, credential_resource_parent,
};
use trogonai_connections_proto::connections::v1alpha1::{AuthorizationRecord, ConnectionLifecycle};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use trogonai_secrets_credentials_proto::state::v1alpha1::{Credential, State, state};
use trogonai_secrets_credentials_proto::v1alpha1::{
    CredentialConnectionSubject, CredentialKind, CredentialLifecycle, CredentialPurpose, CredentialSubject,
    credential_subject,
};

use super::*;
use crate::broker::admission::{AdmissionError, AppObservation, ConnectionObservation, ReleaseObservation};
use crate::broker_credential_history::{
    CredentialHistoryRead, CredentialHistorySnapshot, CredentialHistoryState, RefreshAdmission,
};

fn secret_ref() -> SecretRef {
    SecretRef { id: "a".repeat(43) }
}

fn project_parent() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "custody".to_owned(),
        }),
    }
}

fn connection_id() -> ConnectionId {
    ConnectionId {
        value: "connection-1".to_owned(),
    }
}

fn connection_subject() -> CredentialSubject {
    CredentialSubject {
        subject: Some(credential_subject::Subject::ConnectionRef(Box::new(
            CredentialConnectionSubject {
                resource_parent: MessageField::some(project_parent()),
                connection_id: MessageField::some(connection_id()),
            },
        ))),
    }
}

fn credential_parent() -> CredentialResourceParent {
    CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(project_parent()))),
    }
}

fn connection_ref() -> ConnectionRef {
    ConnectionRef {
        connection_id: MessageField::some(connection_id()),
        configuration_digest: MessageField::some(Digest::default()),
        resource_parent: MessageField::some(project_parent()),
        ..Default::default()
    }
}

fn role() -> CredentialRoleName {
    CredentialRoleName {
        value: "api".to_owned(),
    }
}

fn admitted() -> AdmittedStaticCredential {
    AdmittedStaticCredential {
        tenant_id: trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId {
            value: "tenant-node".to_owned(),
        },
        connection_ref: connection_ref(),
        role: role(),
        kind: StaticCredentialKind::ApiKey,
        binding_generation: 1,
        authorization_generation: 1,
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

fn store_ref(version: u64) -> CredentialRef {
    let identity = CredentialIdentity::derive(
        CredentialScope::source(CredentialOwnerId::new("tenant").expect("owner"), SourceKind::Linear),
        StoreCredentialKind::SecretToken,
    );
    CredentialRef::new(identity, CredentialVersion::new(version).expect("version"))
}

fn connection() -> StaticConnection {
    StaticConnection {
        connection_ref: connection_ref(),
        configuration_digest: Digest::default(),
        lifecycle: ConnectionLifecycle::Active,
        authorization: AuthorizationRecord {
            bindings: vec![binding()],
            authorization_generation: 1,
            ..Default::default()
        },
    }
}

fn credential() -> StaticCredentialState {
    StaticCredentialState {
        secret_ref: secret_ref(),
        kind: CredentialKind::ConnectorApiKey,
        purpose: CredentialPurpose::Live,
        lifecycle: CredentialLifecycle::Active,
        current_version: SecretVersionRef {
            secret: MessageField::some(secret_ref()),
            version: 3,
        },
        subject: connection_subject(),
        resource_parent: credential_parent(),
    }
}

#[derive(Clone)]
struct FakeConnections {
    result: Result<StaticConnection, StaticConnectionError>,
}

impl StaticConnectionSource for FakeConnections {
    async fn load(&self, _reference: &ConnectionRef) -> Result<StaticConnection, StaticConnectionError> {
        self.result.clone()
    }
}

#[derive(Clone)]
struct FakeCredentialState {
    result: Result<Option<StaticCredentialState>, Infallible>,
    calls: Arc<Mutex<usize>>,
}

impl FakeCredentialState {
    fn new(credential: Option<StaticCredentialState>) -> Self {
        Self {
            result: Ok(credential),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl StaticCredentialStateSource for FakeCredentialState {
    type Error = Infallible;

    async fn load(
        &self,
        _admitted: &AdmittedStaticCredential,
        _secret_ref: &SecretRef,
    ) -> Result<Option<StaticCredentialState>, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.result.clone()
    }
}

#[derive(Clone)]
struct FakeStoreRefs {
    result: Result<CredentialRef, Infallible>,
    calls: Arc<Mutex<usize>>,
}

impl FakeStoreRefs {
    fn new(version: u64) -> Self {
        Self {
            result: Ok(store_ref(version)),
            calls: Arc::new(Mutex::new(0)),
        }
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl StaticStoreRefSource for FakeStoreRefs {
    type Error = Infallible;

    async fn resolve(
        &self,
        _admitted: &AdmittedStaticCredential,
        _version: &SecretVersionRef,
    ) -> Result<CredentialRef, Self::Error> {
        *self.calls.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        self.result.clone()
    }
}

fn credential_state() -> Credential {
    Credential {
        secret_ref: MessageField::some(secret_ref()),
        kind: CredentialKind::ConnectorApiKey.into(),
        purpose: CredentialPurpose::Live.into(),
        lifecycle: CredentialLifecycle::Active.into(),
        current_version: MessageField::some(SecretVersionRef {
            secret: MessageField::some(secret_ref()),
            version: 3,
        }),
        subject: MessageField::some(connection_subject()),
        resource_parent: MessageField::some(credential_parent()),
        ..Default::default()
    }
}

fn snapshot(credential: Credential) -> CredentialHistorySnapshot {
    CredentialHistorySnapshot {
        state: CredentialHistoryState(State {
            state: Some(state::State::Present(Box::new(credential))),
        }),
        revision: None,
        stream_id: "credential-stream".to_owned(),
    }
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
        unreachable!("static selection does not admit refresh")
    }
}

struct FakeConnectionHistory {
    result: Result<ConnectionObservation, AdmissionError>,
}

impl ConnectionHistory for FakeConnectionHistory {
    async fn connection(&self, _reference: &ConnectionRef) -> Result<ConnectionObservation, AdmissionError> {
        self.result.clone()
    }

    async fn release(
        &self,
        _reference: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectorReleaseRef,
    ) -> Result<ReleaseObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }

    async fn app(
        &self,
        _reference: &trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ProviderAppRef,
    ) -> Result<AppObservation, AdmissionError> {
        Err(AdmissionError::Unavailable)
    }
}

fn select(
    connection: Result<StaticConnection, StaticConnectionError>,
    credential: Option<StaticCredentialState>,
    store_version: u64,
) -> (
    Result<SelectedStaticCredential, BindingError>,
    FakeCredentialState,
    FakeStoreRefs,
) {
    let credentials = FakeCredentialState::new(credential);
    let store_refs = FakeStoreRefs::new(store_version);
    let bindings = AuthoritativeStaticBindings::new(
        FakeConnections { result: connection },
        credentials.clone(),
        store_refs.clone(),
    );
    (
        futures::executor::block_on(bindings.select(&admitted())),
        credentials,
        store_refs,
    )
}

#[test]
fn the_current_binding_and_material_version_are_selected() {
    let (selected, credentials, store_refs) = select(Ok(connection()), Some(credential()), 3);
    let selected = selected.expect("selected");
    assert_eq!(selected.connection_ref, connection_ref());
    assert_eq!(selected.secret_ref, secret_ref());
    assert_eq!(selected.store_ref, store_ref(3));
    assert_eq!(selected.binding, binding());
    assert_eq!(selected.kind, CredentialKind::ConnectorApiKey);
    assert_eq!(selected.lifecycle, CredentialLifecycle::Active);
    assert_eq!(credentials.calls(), 1);
    assert_eq!(store_refs.calls(), 1);
}

#[test]
fn the_connection_history_adapter_reads_the_current_connection() {
    let history = ConnectionHistoryStaticConnections::new(FakeConnectionHistory {
        result: Ok(ConnectionObservation {
            connection_ref: connection_ref(),
            configuration_digest: Default::default(),
            configuration: Default::default(),
            authorization: connection().authorization,
            owner: Default::default(),
            provider_app_ref: None,
            lifecycle: ConnectionLifecycle::Active,
            mcp_endpoint_origins: Vec::new(),
            acknowledged_egress_hosts: Vec::new(),
            stream_revision: 1,
        }),
    });
    let loaded = futures::executor::block_on(history.load(&connection_ref())).expect("load");
    assert_eq!(loaded, connection());
}

#[test]
fn the_history_adapter_reads_the_authoritative_credential() {
    let history = CredentialHistoryStaticState::new(FakeHistory {
        snapshot: snapshot(credential_state()),
    });
    let loaded = futures::executor::block_on(history.load(&admitted(), &secret_ref())).expect("load");
    assert_eq!(loaded, Some(credential()));
}

#[test]
fn a_connection_that_is_not_active_is_denied() {
    let mut connection = connection();
    connection.lifecycle = ConnectionLifecycle::Degraded;
    assert_eq!(
        select(Ok(connection), Some(credential()), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_connection_ref_mismatch_is_denied() {
    let mut connection = connection();
    connection.connection_ref.connection_id = MessageField::some(ConnectionId {
        value: "other".to_owned(),
    });
    assert_eq!(
        select(Ok(connection), Some(credential()), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_configuration_digest_mismatch_is_denied() {
    let mut connection = connection();
    connection.configuration_digest = Digest {
        algorithm: "sha256".to_owned(),
        value: vec![1; 32],
    };
    assert_eq!(
        select(Ok(connection), Some(credential()), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn an_authorization_generation_change_is_stale() {
    let mut connection = connection();
    connection.authorization.authorization_generation = 2;
    assert_eq!(
        select(Ok(connection), Some(credential()), 3).0,
        Err(BindingError::Stale)
    );
}

#[test]
fn a_missing_role_binding_is_denied() {
    let mut connection = connection();
    connection.authorization.bindings.clear();
    assert_eq!(
        select(Ok(connection), Some(credential()), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_duplicate_role_binding_is_denied() {
    let mut connection = connection();
    connection.authorization.bindings.push(binding());
    assert_eq!(
        select(Ok(connection), Some(credential()), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_binding_generation_change_is_stale() {
    let mut connection = connection();
    connection.authorization.bindings[0].binding_generation = 2;
    assert_eq!(
        select(Ok(connection), Some(credential()), 3).0,
        Err(BindingError::Stale)
    );
}

#[test]
fn a_missing_credential_is_denied() {
    assert_eq!(select(Ok(connection()), None, 3).0, Err(BindingError::Denied));
}

#[test]
fn a_credential_for_another_secret_is_denied() {
    let mut credential = credential();
    credential.secret_ref = SecretRef { id: "b".repeat(43) };
    assert_eq!(
        select(Ok(connection()), Some(credential), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_credential_for_another_connection_is_denied() {
    let mut credential = credential();
    credential.subject = CredentialSubject {
        subject: Some(credential_subject::Subject::ConnectionRef(Box::new(
            CredentialConnectionSubject {
                resource_parent: MessageField::some(project_parent()),
                connection_id: MessageField::some(ConnectionId {
                    value: "other".to_owned(),
                }),
            },
        ))),
    };
    assert_eq!(
        select(Ok(connection()), Some(credential), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_credential_in_another_custody_parent_is_denied() {
    let mut credential = credential();
    credential.resource_parent = CredentialResourceParent {
        scope: Some(credential_resource_parent::Scope::Project(Box::new(
            ProjectResourceParent {
                project_id: MessageField::some(ProjectId {
                    value: "other".to_owned(),
                }),
            },
        ))),
    };
    assert_eq!(
        select(Ok(connection()), Some(credential), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_credential_kind_mismatch_is_denied() {
    let mut credential = credential();
    credential.kind = CredentialKind::OauthTokenSet;
    assert_eq!(
        select(Ok(connection()), Some(credential), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_non_live_credential_is_denied() {
    let mut credential = credential();
    credential.purpose = CredentialPurpose::Staged;
    assert_eq!(
        select(Ok(connection()), Some(credential), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_current_version_for_another_secret_is_denied() {
    let mut credential = credential();
    credential.current_version.secret = MessageField::some(SecretRef { id: "b".repeat(43) });
    assert_eq!(
        select(Ok(connection()), Some(credential), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_zero_current_version_is_denied() {
    let mut credential = credential();
    credential.current_version.version = 0;
    assert_eq!(
        select(Ok(connection()), Some(credential), 3).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_store_reference_for_another_version_is_denied() {
    assert_eq!(
        select(Ok(connection()), Some(credential()), 4).0,
        Err(BindingError::Denied)
    );
}

#[test]
fn a_connection_read_failure_is_unavailable() {
    assert_eq!(
        select(Err(StaticConnectionError::Unavailable), Some(credential()), 3).0,
        Err(BindingError::Unavailable)
    );
}

#[test]
fn an_unusable_credential_is_passed_through_for_reconnect() {
    let mut credential = credential();
    credential.lifecycle = CredentialLifecycle::Unusable;
    let selected = select(Ok(connection()), Some(credential), 3).0.expect("selected");
    assert_eq!(selected.lifecycle, CredentialLifecycle::Unusable);
}

#[test]
fn an_unimplemented_store_reference_source_fails_closed() {
    let bindings = AuthoritativeStaticBindings::new(
        FakeConnections {
            result: Ok(connection()),
        },
        FakeCredentialState::new(Some(credential())),
        UnavailableFacts,
    );
    assert_eq!(
        futures::executor::block_on(bindings.select(&admitted())),
        Err(BindingError::Unavailable)
    );
}
