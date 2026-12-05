use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use buffa::Message as _;
use sha2::{Digest as _, Sha256};
use trogonai_proto::connections::catalog::state::v1alpha1::ConnectorRelease;
use trogonai_proto::connections::catalog::v1alpha1 as catalog_v1;
use trogonai_proto::connections::connections::state::v1alpha1::Connection;
use trogonai_proto::connections::connections::v1alpha1 as connections_v1;
use trogonai_proto::connections::control::v1alpha1 as control_v1;
use trogonai_proto::connections::provider_apps::state::v1alpha1::ProviderApp;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::material::v1alpha1 as material_v1;
use trogonai_proto::secrets::broker::v1alpha1::StaticCredentialKind;

use super::*;
use crate::admin::{AdminNamespace, InMemoryAdminRequests};
use crate::connections::{ReserveConnection, UpdateConnection};
use crate::provisioning::ProvisioningWrite;

const PROJECT: &str = "project-1";
const CONNECTION: &str = "connection-1";
const REQUEST_ID: &str = "00000000-0000-4000-8000-000000000001";
const NOW: i64 = 1_000_000;

struct FixedClock;

impl Clock for FixedClock {
    fn now_seconds(&self) -> i64 {
        NOW
    }
}

#[derive(Debug, thiserror::Error)]
#[error("custody unavailable")]
struct CustodyError;

#[derive(Default)]
struct FakeStore {
    releases: Mutex<HashMap<String, (ConnectorRelease, u64)>>,
    connections: Mutex<HashMap<(String, String), (Connection, u64)>>,
    reads: Mutex<Vec<&'static str>>,
}

impl FakeStore {
    fn reads(&self) -> Vec<&'static str> {
        self.reads.lock().expect("reads").clone()
    }
}

impl OnboardingStore for FakeStore {
    type Error = std::convert::Infallible;

    async fn load_release(
        &self,
        _parent: &types::ConnectorReleaseParent,
        release_id: &str,
    ) -> Result<Option<(ConnectorRelease, u64)>, Self::Error> {
        self.reads.lock().expect("reads").push("release");
        Ok(self.releases.lock().expect("releases").get(release_id).cloned())
    }

    async fn load_app(
        &self,
        _parent: &types::ProviderAppParent,
        _app_id: &str,
    ) -> Result<Option<(ProviderApp, u64)>, Self::Error> {
        Ok(None)
    }

    async fn list_apps(
        &self,
        _parent: &types::ProviderAppParent,
        _page_size: u32,
        _page_token: Option<&str>,
    ) -> Result<(Vec<resources_v1::ProviderAppResource>, Option<String>), Self::Error> {
        Ok((Vec::new(), None))
    }

    async fn load_connection(
        &self,
        parent: &types::ProjectResourceParent,
        connection_id: &str,
    ) -> Result<Option<(Connection, u64)>, Self::Error> {
        self.reads.lock().expect("reads").push("connection");
        let project = parent
            .project_id
            .as_option()
            .map(|id| id.value.clone())
            .unwrap_or_default();
        Ok(self
            .connections
            .lock()
            .expect("connections")
            .get(&(project, connection_id.to_owned()))
            .cloned())
    }

    async fn reserve_connection(&self, _command: ReserveConnection) -> Result<u64, Self::Error> {
        Ok(1)
    }

    async fn update_connection(&self, _command: UpdateConnection, _expected_revision: u64) -> Result<u64, Self::Error> {
        Ok(1)
    }

    async fn save_provisioning(&self, _provisioning: types::ProvisioningRef) -> Result<ProvisioningWrite, Self::Error> {
        Ok(ProvisioningWrite::Recorded)
    }

    async fn load_provisioning(&self, _operation_id: &str) -> Result<Option<types::ProvisioningRef>, Self::Error> {
        Ok(None)
    }
}

#[derive(Clone, Default)]
struct FakeCustody {
    provision_requests: Arc<Mutex<Vec<material_v1::ProvisionStaticConnectionRequest>>>,
    replace_requests: Arc<Mutex<Vec<material_v1::ReplaceStaticCredentialRequest>>>,
    provision_receipt: Arc<Mutex<Option<control_v1::ControlRequestRecord>>>,
    replace_receipt: Arc<Mutex<Option<control_v1::ControlRequestRecord>>>,
}

impl StaticCredentialClient for FakeCustody {
    type Error = CustodyError;

    async fn provision(
        &self,
        request: material_v1::ProvisionStaticConnectionRequest,
    ) -> Result<material_v1::ProvisionStaticConnectionResponse, Self::Error> {
        self.provision_requests
            .lock()
            .expect("provision requests")
            .push(request.clone());
        let intent = request.intent.as_option().expect("intent");
        let parent = intent.parent.as_option().expect("parent").clone();
        let request_id = intent
            .mutation
            .as_option()
            .and_then(|mutation| mutation.request_id.as_option())
            .map(|id| id.value.clone())
            .expect("request id");
        let receipt = self
            .provision_receipt
            .lock()
            .expect("provision receipt")
            .clone()
            .unwrap_or_else(|| {
                receipt(
                    control_v1::ControlAction::ProvisionStaticConnection,
                    &parent,
                    &request_id,
                )
            });
        Ok(material_v1::ProvisionStaticConnectionResponse {
            receipt: receipt.into(),
        })
    }

    async fn replace(
        &self,
        request: material_v1::ReplaceStaticCredentialRequest,
    ) -> Result<material_v1::ReplaceStaticCredentialResponse, Self::Error> {
        self.replace_requests
            .lock()
            .expect("replace requests")
            .push(request.clone());
        let intent = request.intent.as_option().expect("intent");
        let parent = intent
            .resource
            .as_option()
            .and_then(|resource| resource.resource_parent.as_option())
            .expect("parent")
            .clone();
        let request_id = intent
            .mutation
            .as_option()
            .and_then(|mutation| mutation.request_id.as_option())
            .map(|id| id.value.clone())
            .expect("request id");
        let receipt = self
            .replace_receipt
            .lock()
            .expect("replace receipt")
            .clone()
            .unwrap_or_else(|| receipt(control_v1::ControlAction::ReplaceStaticCredential, &parent, &request_id));
        Ok(material_v1::ReplaceStaticCredentialResponse {
            receipt: receipt.into(),
        })
    }
}

#[derive(Clone)]
struct RecordingAuthorizer {
    allow: bool,
    calls: Arc<Mutex<Vec<(AdminAction, AdminParent)>>>,
}

impl RecordingAuthorizer {
    fn new(allow: bool) -> Self {
        Self {
            allow,
            calls: Arc::default(),
        }
    }
}

impl AdminAuthorizer for RecordingAuthorizer {
    fn authorize(&self, _context: &AdminContext, action: AdminAction, parent: &AdminParent) -> Result<(), AdminError> {
        self.calls
            .lock()
            .expect("authorizer calls")
            .push((action, parent.clone()));
        if self.allow {
            Ok(())
        } else {
            Err(AdminError::PermissionDenied)
        }
    }
}

fn context() -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant("tenant".to_owned()),
        principal: "operator".to_owned(),
    }
}

fn project_parent(project: &str) -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: project.to_owned(),
        }
        .into(),
    }
}

fn connection_resource(project: &str, connection: &str) -> resources_v1::ConnectionResourceName {
    resources_v1::ConnectionResourceName {
        resource_parent: project_parent(project).into(),
        connection_id: types::ConnectionId {
            value: connection.to_owned(),
        }
        .into(),
    }
}

fn mutation(expected_revision: Option<u64>) -> control_v1::ControlMutation {
    control_v1::ControlMutation {
        request_id: control_v1::ControlRequestId {
            value: REQUEST_ID.to_owned(),
        }
        .into(),
        issued_at: buffa_types::google::protobuf::Timestamp {
            seconds: NOW,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        expected_revision,
    }
}

fn release(kind: StaticCredentialKind) -> ConnectorRelease {
    let (method, role_kind, placement) = match kind {
        StaticCredentialKind::ApiKey => (
            catalog_v1::AuthenticationMethod::ApiKey,
            catalog_v1::CredentialRoleKind::ApiKey,
            catalog_v1::credential_injection::Placement::Bearer(Box::default()),
        ),
        StaticCredentialKind::Basic => (
            catalog_v1::AuthenticationMethod::Basic,
            catalog_v1::CredentialRoleKind::BasicCredential,
            catalog_v1::credential_injection::Placement::Basic(Box::default()),
        ),
        StaticCredentialKind::Unspecified => panic!("unspecified static kind"),
    };
    let role = types::CredentialRoleName {
        value: "access".to_owned(),
    };
    let definition = catalog_v1::ConnectorDefinition {
        authentication_methods: vec![method.into()],
        credential_roles: vec![catalog_v1::CredentialRoleDefinition {
            role: role.clone().into(),
            kind: role_kind.into(),
            authentication_method: method.into(),
        }],
        proxy: catalog_v1::ProxyProfile {
            credential_injections: vec![catalog_v1::CredentialInjection {
                role: role.into(),
                placement: Some(placement),
            }],
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    let bytes = definition.encode_to_vec();
    ConnectorRelease {
        release_id: types::ConnectorReleaseId {
            value: "release".to_owned(),
        }
        .into(),
        definition: definition.into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: Sha256::digest(&bytes).to_vec(),
        }
        .into(),
        definition_bytes: bytes,
        standing: catalog_v1::ConnectorReleaseStanding::Published.into(),
        deprecation: Default::default(),
        block_reason: None,
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "example".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn release_ref(release: &ConnectorRelease) -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: release.release_id.clone(),
        definition_digest: release.definition_digest.clone(),
        resource_parent: release.resource_parent.clone(),
    }
}

fn receipt(
    action: control_v1::ControlAction,
    parent: &types::ProjectResourceParent,
    request_id: &str,
) -> control_v1::ControlRequestRecord {
    control_v1::ControlRequestRecord {
        request_id: control_v1::ControlRequestId {
            value: request_id.to_owned(),
        }
        .into(),
        action: action.into(),
        phase: control_v1::ControlRequestPhase::Committed.into(),
        connection: connection_resource(
            parent
                .project_id
                .as_option()
                .map(|id| id.value.as_str())
                .unwrap_or_default(),
            CONNECTION,
        )
        .into(),
        accepted_at: buffa_types::google::protobuf::Timestamp {
            seconds: NOW,
            nanos: 0,
            ..Default::default()
        }
        .into(),
        resource_parent: parent.clone().into(),
        ..Default::default()
    }
}

fn provision_request(
    release: &ConnectorRelease,
    kind: StaticCredentialKind,
    sealed: &[u8],
) -> material_v1::ProvisionStaticConnectionRequest {
    material_v1::ProvisionStaticConnectionRequest {
        intent: material_v1::ProvisionStaticConnectionIntent {
            parent: project_parent(PROJECT).into(),
            mutation: mutation(None).into(),
            connector_release: release_ref(release).into(),
            kind: kind.into(),
        }
        .into(),
        xkey_sealed_submission: sealed.to_vec(),
    }
}

fn replace_request(sealed: &[u8]) -> material_v1::ReplaceStaticCredentialRequest {
    material_v1::ReplaceStaticCredentialRequest {
        intent: material_v1::ReplaceStaticCredentialIntent {
            resource: connection_resource(PROJECT, CONNECTION).into(),
            mutation: mutation(Some(1)).into(),
        }
        .into(),
        xkey_sealed_submission: sealed.to_vec(),
    }
}

fn project_owner(project: &str) -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Project(Box::new(types::ProjectOwner {
            project_id: ProjectId {
                value: project.to_owned(),
            }
            .into(),
        }))),
    }
}

fn person_owner(principal: &str) -> types::ConnectionOwner {
    types::ConnectionOwner {
        owner: Some(types::connection_owner::Owner::Person(Box::new(types::PersonOwner {
            principal_id: types::PrincipalId {
                value: principal.to_owned(),
            }
            .into(),
        }))),
    }
}

fn connection(owner: types::ConnectionOwner) -> Connection {
    Connection {
        id: types::ConnectionId {
            value: CONNECTION.to_owned(),
        }
        .into(),
        owner: owner.into(),
        resource_parent: project_parent(PROJECT).into(),
        configuration: connections_v1::CommittedConfiguration {
            configuration: connections_v1::ConnectionConfiguration {
                authentication: connections_v1::Authentication {
                    method: Some(connections_v1::authentication::Method::ApiCredential(Box::default())),
                }
                .into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

fn onboarding(
    store: FakeStore,
    custody: FakeCustody,
    authorizer: RecordingAuthorizer,
) -> StaticOnboarding<FakeStore, FakeCustody, InMemoryAdminRequests, RecordingAuthorizer> {
    StaticOnboarding::new(store, custody, InMemoryAdminRequests::new(), authorizer).with_clock(FixedClock)
}

#[tokio::test]
async fn provision_denies_before_release_or_custody_reads() {
    let release = release(StaticCredentialKind::ApiKey);
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let custody = FakeCustody::default();
    let service = onboarding(store, custody.clone(), RecordingAuthorizer::new(false));

    assert_eq!(
        service
            .provision_static_connection(
                &context(),
                provision_request(&release, StaticCredentialKind::ApiKey, b"sealed")
            )
            .await,
        Err(AdminError::PermissionDenied)
    );
    assert!(service.store.reads().is_empty());
    assert!(custody.provision_requests.lock().expect("requests").is_empty());
}

#[tokio::test]
async fn provision_uses_project_administration_authority() {
    let release = release(StaticCredentialKind::ApiKey);
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let authorizer = RecordingAuthorizer::new(true);
    let service = onboarding(store, FakeCustody::default(), authorizer.clone());

    service
        .provision_static_connection(
            &context(),
            provision_request(&release, StaticCredentialKind::ApiKey, b"sealed"),
        )
        .await
        .expect("provision");

    let calls = authorizer.calls.lock().expect("calls").clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, AdminAction::CreateApp);
    assert_eq!(
        calls[0].1,
        AdminParent::App(types::ProviderAppParent {
            scope: Some(types::provider_app_parent::Scope::Project(Box::new(project_parent(
                PROJECT
            )))),
        })
    );
}

#[tokio::test]
async fn provision_rejects_an_ambiguous_static_role() {
    let mut release = release(StaticCredentialKind::ApiKey);
    let mut definition = release.definition.as_option().expect("definition").clone();
    definition.credential_roles.push(definition.credential_roles[0].clone());
    let bytes = definition.encode_to_vec();
    release.definition = definition.into();
    release.definition_bytes = bytes.clone();
    release.definition_digest = types::Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&bytes).to_vec(),
    }
    .into();
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let custody = FakeCustody::default();
    let service = onboarding(store, custody.clone(), RecordingAuthorizer::new(true));
    assert_eq!(
        service
            .provision_static_connection(
                &context(),
                provision_request(&release, StaticCredentialKind::ApiKey, b"sealed")
            )
            .await,
        Err(AdminError::ResourceNotAvailable)
    );
    assert!(custody.provision_requests.lock().expect("requests").is_empty());
}

#[tokio::test]
async fn exact_retry_replays_the_stored_receipt_without_a_second_custody_call() {
    let release = release(StaticCredentialKind::ApiKey);
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let custody = FakeCustody::default();
    let service = onboarding(store, custody.clone(), RecordingAuthorizer::new(true));
    let request = provision_request(&release, StaticCredentialKind::ApiKey, b"sealed");

    let first = service
        .provision_static_connection(&context(), request.clone())
        .await
        .expect("first");
    let second = service
        .provision_static_connection(&context(), request)
        .await
        .expect("replay");

    assert_eq!(first, second);
    assert_eq!(custody.provision_requests.lock().expect("requests").len(), 1);
}

#[tokio::test]
async fn changed_sealed_material_reaches_custody_instead_of_replaying() {
    let release = release(StaticCredentialKind::ApiKey);
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let custody = FakeCustody::default();
    let service = onboarding(store, custody.clone(), RecordingAuthorizer::new(true));

    service
        .provision_static_connection(
            &context(),
            provision_request(&release, StaticCredentialKind::ApiKey, b"first"),
        )
        .await
        .expect("first");
    service
        .provision_static_connection(
            &context(),
            provision_request(&release, StaticCredentialKind::ApiKey, b"second"),
        )
        .await
        .expect("second");

    assert_eq!(custody.provision_requests.lock().expect("requests").len(), 2);
}

#[tokio::test]
async fn a_fresh_seal_for_an_existing_request_reaches_custody_after_issuance_expires() {
    use std::sync::atomic::{AtomicI64, Ordering};

    struct ClockAt(Arc<AtomicI64>);
    impl Clock for ClockAt {
        fn now_seconds(&self) -> i64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    let release = release(StaticCredentialKind::ApiKey);
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let custody = FakeCustody::default();
    let now = Arc::new(AtomicI64::new(NOW));
    let service = onboarding(store, custody.clone(), RecordingAuthorizer::new(true)).with_clock(ClockAt(now.clone()));
    let first = service
        .provision_static_connection(
            &context(),
            provision_request(&release, StaticCredentialKind::ApiKey, b"first seal"),
        )
        .await
        .expect("first custody receipt");
    now.store(NOW + 601, Ordering::Relaxed);

    let recovered = service
        .provision_static_connection(
            &context(),
            provision_request(&release, StaticCredentialKind::ApiKey, b"fresh seal"),
        )
        .await
        .expect("custody verifies the fresh seal against its existing request");

    assert_eq!(recovered, first);
    let other_operator = AdminContext {
        principal: "other-operator".to_owned(),
        ..context()
    };
    assert_eq!(
        service
            .provision_static_connection(
                &other_operator,
                provision_request(&release, StaticCredentialKind::ApiKey, b"unseen seal"),
            )
            .await,
        Err(AdminError::RequestExpired)
    );
    assert_eq!(custody.provision_requests.lock().expect("requests").len(), 2);
}

#[tokio::test]
async fn provision_rejects_a_receipt_for_another_action() {
    let release = release(StaticCredentialKind::ApiKey);
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let custody = FakeCustody::default();
    *custody.provision_receipt.lock().expect("receipt") = Some(receipt(
        control_v1::ControlAction::ReplaceStaticCredential,
        &project_parent(PROJECT),
        REQUEST_ID,
    ));
    let service = onboarding(store, custody, RecordingAuthorizer::new(true));

    assert_eq!(
        service
            .provision_static_connection(
                &context(),
                provision_request(&release, StaticCredentialKind::ApiKey, b"sealed")
            )
            .await,
        Err(AdminError::Internal(
            "static custody receipt does not match the request".to_owned()
        ))
    );
}

#[tokio::test]
async fn replacement_uses_the_live_connection_owner_and_static_method() {
    let store = FakeStore::default();
    store.connections.lock().expect("connections").insert(
        (PROJECT.to_owned(), CONNECTION.to_owned()),
        (connection(project_owner(PROJECT)), 1),
    );
    let custody = FakeCustody::default();
    let service = onboarding(store, custody.clone(), RecordingAuthorizer::new(true));

    service
        .replace_static_credential(&context(), replace_request(b"first"))
        .await
        .expect("replace");
    assert_eq!(custody.replace_requests.lock().expect("requests").len(), 1);

    service.store.connections.lock().expect("connections").insert(
        (PROJECT.to_owned(), CONNECTION.to_owned()),
        (connection(person_owner("alice")), 2),
    );
    assert_eq!(
        service
            .replace_static_credential(&context(), replace_request(b"second"))
            .await,
        Err(AdminError::PermissionDenied)
    );
    assert_eq!(custody.replace_requests.lock().expect("requests").len(), 1);
}

#[tokio::test]
async fn get_control_request_returns_static_receipts_only() {
    let release = release(StaticCredentialKind::ApiKey);
    let store = FakeStore::default();
    store
        .releases
        .lock()
        .expect("releases")
        .insert("release".to_owned(), (release.clone(), 1));
    let service = onboarding(store, FakeCustody::default(), RecordingAuthorizer::new(true));
    service
        .provision_static_connection(
            &context(),
            provision_request(&release, StaticCredentialKind::ApiKey, b"sealed"),
        )
        .await
        .expect("provision");

    let request = control_v1::GetControlRequestRequest {
        parent: project_parent(PROJECT).into(),
        request_id: control_v1::ControlRequestId {
            value: REQUEST_ID.to_owned(),
        }
        .into(),
        action: control_v1::ControlAction::ProvisionStaticConnection.into(),
    };
    let response = service
        .get_control_request(&context(), request.clone())
        .await
        .expect("receipt");
    assert_eq!(
        response
            .receipt
            .as_option()
            .and_then(|receipt| receipt.action.as_known()),
        Some(control_v1::ControlAction::ProvisionStaticConnection)
    );

    let wrong_action = control_v1::GetControlRequestRequest {
        action: control_v1::ControlAction::ProvisionGrantConnection.into(),
        ..request
    };
    assert_eq!(
        service.get_control_request(&context(), wrong_action).await,
        Err(AdminError::ResourceNotAvailable)
    );
}
