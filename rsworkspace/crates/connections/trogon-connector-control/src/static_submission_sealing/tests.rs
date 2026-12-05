use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use buffa::Message as _;
use nkeys::XKey;
use trogonai_proto::connections::control::v1alpha1 as control_v1;
use trogonai_proto::connections::resources::v1alpha1 as resources_v1;
use trogonai_proto::connections::types::v1alpha1 as types;
use trogonai_proto::hierarchy::v1alpha1::NodeId;
use trogonai_proto::projects::projects::v1alpha1::ProjectId;
use trogonai_proto::secrets::broker::material::v1alpha1 as material_v1;
use trogonai_proto::secrets::broker::v1alpha1::StaticCredentialKind;

use super::*;

const API_KEY: &[u8] = b"api-key-plaintext-marker";
const BASIC_USERNAME: &[u8] = b"basic-user-marker";
const BASIC_PASSWORD: &[u8] = b"basic-password-marker";
const REQUEST_ID: &str = "00000000-0000-4000-8000-000000000001";
const NOW: i64 = 1_000_000;

#[derive(Debug, thiserror::Error)]
#[error("sender is not registered")]
struct RegistrationError;

#[derive(Debug, thiserror::Error)]
#[error("tenant directory unavailable")]
struct TenantDirectoryError;

#[derive(Clone)]
struct FakeTenantDirectory {
    node: Arc<Mutex<Option<NodeId>>>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl FakeTenantDirectory {
    fn resolving(value: &str) -> Self {
        Self {
            node: Arc::new(Mutex::new(Some(NodeId {
                value: value.to_owned(),
            }))),
            calls: Arc::default(),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("tenant directory calls").clone()
    }
}

impl StaticSubmissionTenantDirectory for FakeTenantDirectory {
    type Error = TenantDirectoryError;

    async fn tenant_node(&self, tenant_account: &str) -> Result<NodeId, Self::Error> {
        self.calls
            .lock()
            .expect("tenant directory calls")
            .push(tenant_account.to_owned());
        self.node
            .lock()
            .expect("tenant node")
            .clone()
            .ok_or(TenantDirectoryError)
    }
}

#[derive(Clone, Default)]
struct FakeRegistration {
    registered: BTreeSet<String>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl FakeRegistration {
    fn allowing(public_key: String) -> Self {
        Self {
            registered: BTreeSet::from([public_key]),
            calls: Arc::default(),
        }
    }

    fn denying() -> Self {
        Self::default()
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("registration calls").clone()
    }
}

impl XkeyRegistration for FakeRegistration {
    type Error = RegistrationError;

    async fn require_registered(&self, public_key: &str) -> Result<(), Self::Error> {
        self.calls
            .lock()
            .expect("registration calls")
            .push(public_key.to_owned());
        if self.registered.contains(public_key) {
            Ok(())
        } else {
            Err(RegistrationError)
        }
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

    fn calls(&self) -> Vec<(AdminAction, AdminParent)> {
        self.calls.lock().expect("authorizer calls").clone()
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

struct Fixture {
    sealer: StaticSubmissionSealer<RecordingAuthorizer, FakeRegistration, FakeTenantDirectory>,
    custody: XKey,
    sender_public: XKey,
    authorizer: RecordingAuthorizer,
    registration: FakeRegistration,
    tenants: FakeTenantDirectory,
}

fn fixture(allow: bool, registered: bool) -> Fixture {
    let sender = XKey::new();
    let custody = XKey::new();
    let sender_public = XKey::from_public_key(&sender.public_key()).expect("sender public");
    let authorizer = RecordingAuthorizer::new(allow);
    let registration = if registered {
        FakeRegistration::allowing(sender.public_key())
    } else {
        FakeRegistration::denying()
    };
    let tenants = FakeTenantDirectory::resolving("tenant-node");
    let sealer = StaticSubmissionSealer::new(
        authorizer.clone(),
        ManagementEdgeXkey::from_seed(&sender.seed().expect("sender seed")).expect("sender xkey"),
        CustodyXkeyPin::from_public_key(&custody.public_key()).expect("custody pin"),
        registration.clone(),
        tenants.clone(),
    );
    Fixture {
        sealer,
        custody,
        sender_public,
        authorizer,
        registration,
        tenants,
    }
}

fn context() -> AdminContext {
    AdminContext {
        namespace: AdminNamespace::Tenant("tenant".to_owned()),
        principal: "operator".to_owned(),
    }
}

fn project_parent() -> types::ProjectResourceParent {
    types::ProjectResourceParent {
        project_id: ProjectId {
            value: "project".to_owned(),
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

fn release_ref() -> types::ConnectorReleaseRef {
    types::ConnectorReleaseRef {
        release_id: types::ConnectorReleaseId {
            value: "release".to_owned(),
        }
        .into(),
        definition_digest: types::Digest {
            algorithm: "sha256".to_owned(),
            value: vec![7; 32],
        }
        .into(),
        resource_parent: types::ConnectorReleaseParent {
            connector_id: types::ConnectorId {
                value: "connector".to_owned(),
            }
            .into(),
        }
        .into(),
    }
}

fn provision_intent(kind: StaticCredentialKind) -> material_v1::ProvisionStaticConnectionIntent {
    material_v1::ProvisionStaticConnectionIntent {
        parent: project_parent().into(),
        mutation: mutation(None).into(),
        connector_release: release_ref().into(),
        kind: kind.into(),
    }
}

fn replace_intent() -> material_v1::ReplaceStaticCredentialIntent {
    material_v1::ReplaceStaticCredentialIntent {
        resource: resources_v1::ConnectionResourceName {
            resource_parent: project_parent().into(),
            connection_id: types::ConnectionId {
                value: "connection".to_owned(),
            }
            .into(),
        }
        .into(),
        mutation: mutation(Some(4)).into(),
    }
}

fn open_submission(fixture: &Fixture, ciphertext: &[u8]) -> material_v1::StaticCredentialSubmission {
    let plaintext = fixture
        .custody
        .open(ciphertext, &fixture.sender_public)
        .expect("open submission");
    material_v1::StaticCredentialSubmission::decode_from_slice(&plaintext).expect("decode submission")
}

#[tokio::test]
async fn provision_binds_the_exact_outer_intent_and_api_key_to_the_custody_pin() {
    let fixture = fixture(true, true);
    let intent = provision_intent(StaticCredentialKind::ApiKey);

    let sealed = fixture
        .sealer
        .seal_provision(&context(), &intent, StaticCredentialMaterial::api_key(API_KEY))
        .await
        .expect("seal provision");

    assert_eq!(sealed.intent(), &intent);
    assert!(sealed.ciphertext_len() <= MAX_SEALED_STATIC_SUBMISSION_BYTES);
    let debug = format!("{sealed:?}");
    assert!(debug.contains("<redacted>"));
    assert!(!debug.contains("api-key-plaintext-marker"));

    let request = sealed.into_request();
    assert_eq!(request.intent.as_option(), Some(&intent));
    let submission = open_submission(&fixture, &request.xkey_sealed_submission);
    assert_eq!(
        submission.tenant_id.as_option().map(|id| id.value.as_str()),
        Some("tenant-node")
    );
    assert_eq!(
        submission.operator_id.as_option().map(|id| id.value.as_str()),
        Some("operator")
    );
    match submission.action.as_ref() {
        Some(material_v1::static_credential_submission::Action::Provision(inner)) => {
            assert_eq!(inner.as_ref(), &intent);
        }
        _ => panic!("expected provision action"),
    }
    match submission.material.as_ref() {
        Some(material_v1::static_credential_submission::Material::ApiKey(bytes)) => {
            assert_eq!(bytes.as_slice(), API_KEY);
        }
        _ => panic!("expected API-key material"),
    }
    let calls = fixture.authorizer.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|(action, _)| *action == AdminAction::CreateApp));
    assert_eq!(fixture.registration.calls(), vec![fixture.sender_public.public_key()]);
    assert_eq!(fixture.tenants.calls(), vec!["tenant"]);
}

#[tokio::test]
async fn basic_material_uses_the_reviewed_wire_shape_without_claiming_storage() {
    let fixture = fixture(true, true);
    let intent = provision_intent(StaticCredentialKind::Basic);

    let sealed = fixture
        .sealer
        .seal_provision(
            &context(),
            &intent,
            StaticCredentialMaterial::basic(BASIC_USERNAME, BASIC_PASSWORD),
        )
        .await
        .expect("seal Basic provision");

    let request = sealed.into_request();
    let submission = open_submission(&fixture, &request.xkey_sealed_submission);
    match submission.material.as_ref() {
        Some(material_v1::static_credential_submission::Material::Basic(basic)) => {
            assert_eq!(basic.username.as_slice(), BASIC_USERNAME);
            assert_eq!(basic.password.as_slice(), BASIC_PASSWORD);
        }
        _ => panic!("expected Basic material"),
    }
}

#[tokio::test]
async fn replacement_binds_the_observed_connection_and_material() {
    let fixture = fixture(true, true);
    let intent = replace_intent();

    let sealed = fixture
        .sealer
        .seal_replacement(
            &context(),
            &intent,
            StaticCredentialMaterial::basic(BASIC_USERNAME, BASIC_PASSWORD),
        )
        .await
        .expect("seal replacement");

    assert_eq!(sealed.intent(), &intent);
    let request = sealed.into_request();
    let submission = open_submission(&fixture, &request.xkey_sealed_submission);
    match submission.action.as_ref() {
        Some(material_v1::static_credential_submission::Action::Replace(inner)) => {
            assert_eq!(inner.as_ref(), &intent);
        }
        _ => panic!("expected replacement action"),
    }
    let calls = fixture.authorizer.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|(action, _)| *action == AdminAction::UpdateApp));
}

#[tokio::test]
async fn authorization_denial_precedes_registration_and_sealing() {
    let fixture = fixture(false, true);

    let result = fixture
        .sealer
        .seal_provision(
            &context(),
            &provision_intent(StaticCredentialKind::ApiKey),
            StaticCredentialMaterial::api_key(API_KEY),
        )
        .await;

    assert!(matches!(
        result,
        Err(StaticSubmissionSealError::Authorization(AdminError::PermissionDenied))
    ));
    assert!(fixture.registration.calls().is_empty());
    assert_eq!(fixture.authorizer.calls().len(), 1);
}

#[tokio::test]
async fn an_unregistered_sender_is_never_used() {
    let fixture = fixture(true, false);

    let result = fixture
        .sealer
        .seal_provision(
            &context(),
            &provision_intent(StaticCredentialKind::ApiKey),
            StaticCredentialMaterial::api_key(API_KEY),
        )
        .await;

    assert!(matches!(result, Err(StaticSubmissionSealError::SenderRegistration(_))));
    assert_eq!(fixture.registration.calls().len(), 1);
    assert_eq!(fixture.authorizer.calls().len(), 1);
}

#[tokio::test]
async fn tenant_account_resolution_precedes_the_final_authorization_and_seal() {
    let fixture = fixture(true, true);
    *fixture.tenants.node.lock().expect("tenant node") = None;

    let result = fixture
        .sealer
        .seal_provision(
            &context(),
            &provision_intent(StaticCredentialKind::ApiKey),
            StaticCredentialMaterial::api_key(API_KEY),
        )
        .await;

    assert!(matches!(result, Err(StaticSubmissionSealError::TenantDirectory(_))));
    assert_eq!(fixture.tenants.calls(), vec!["tenant"]);
    assert_eq!(fixture.authorizer.calls().len(), 1);
}

#[tokio::test]
async fn an_invalid_hierarchy_node_is_not_sealed() {
    let fixture = fixture(true, true);
    *fixture.tenants.node.lock().expect("tenant node") = Some(NodeId {
        value: "not a node".to_owned(),
    });

    let result = fixture
        .sealer
        .seal_provision(
            &context(),
            &provision_intent(StaticCredentialKind::ApiKey),
            StaticCredentialMaterial::api_key(API_KEY),
        )
        .await;

    assert!(matches!(
        result,
        Err(StaticSubmissionSealError::Validation(
            StaticSubmissionValidationError::InvalidTenantNode
        ))
    ));
}

#[tokio::test]
async fn platform_context_cannot_seal_tenant_static_material() {
    let fixture = fixture(true, true);
    let platform = AdminContext {
        namespace: AdminNamespace::Platform,
        principal: "operator".to_owned(),
    };

    let result = fixture
        .sealer
        .seal_provision(
            &platform,
            &provision_intent(StaticCredentialKind::ApiKey),
            StaticCredentialMaterial::api_key(API_KEY),
        )
        .await;

    assert!(matches!(
        result,
        Err(StaticSubmissionSealError::Validation(
            StaticSubmissionValidationError::TenantRequired
        ))
    ));
    assert!(fixture.authorizer.calls().is_empty());
    assert!(fixture.registration.calls().is_empty());
}

#[tokio::test]
async fn provisioning_kind_and_material_must_match() {
    let fixture = fixture(true, true);

    let result = fixture
        .sealer
        .seal_provision(
            &context(),
            &provision_intent(StaticCredentialKind::ApiKey),
            StaticCredentialMaterial::basic(BASIC_USERNAME, BASIC_PASSWORD),
        )
        .await;

    assert!(matches!(
        result,
        Err(StaticSubmissionSealError::Validation(
            StaticSubmissionValidationError::MaterialKindMismatch
        ))
    ));
    assert!(fixture.registration.calls().is_empty());
}

#[tokio::test]
async fn unsupported_static_kind_is_rejected() {
    let fixture = fixture(true, true);

    let result = fixture
        .sealer
        .seal_provision(
            &context(),
            &provision_intent(StaticCredentialKind::Unspecified),
            StaticCredentialMaterial::api_key(API_KEY),
        )
        .await;

    assert!(matches!(
        result,
        Err(StaticSubmissionSealError::Validation(
            StaticSubmissionValidationError::UnsupportedCredentialKind
        ))
    ));
    assert!(fixture.registration.calls().is_empty());
}

#[tokio::test]
async fn material_outside_the_wire_bounds_is_rejected() {
    let fixture = fixture(true, true);

    let result = fixture
        .sealer
        .seal_provision(
            &context(),
            &provision_intent(StaticCredentialKind::ApiKey),
            StaticCredentialMaterial::api_key(b""),
        )
        .await;

    assert!(matches!(
        result,
        Err(StaticSubmissionSealError::Validation(
            StaticSubmissionValidationError::Material(StaticCredentialMaterialError::ApiKeyLength(0))
        ))
    ));
    assert!(fixture.registration.calls().is_empty());
}

#[tokio::test]
async fn the_sealed_body_is_capped_at_96_kib() {
    let fixture = fixture(true, true);
    let mut intent = provision_intent(StaticCredentialKind::ApiKey);
    intent
        .connector_release
        .get_or_insert_default()
        .release_id
        .get_or_insert_default()
        .value = "r".repeat(MAX_SEALED_STATIC_SUBMISSION_BYTES + 1);

    let action = material_v1::static_credential_submission::Action::Provision(Box::new(intent));
    let result = fixture.sealer.seal(
        &NodeId {
            value: "tenant-node".to_owned(),
        },
        "operator",
        action,
        StaticCredentialMaterial::api_key(API_KEY),
    );

    assert!(matches!(result, Err(StaticSubmissionSealError::CiphertextTooLarge)));
}

#[tokio::test]
async fn the_typed_intent_is_capped_at_16_kib() {
    let fixture = fixture(true, true);
    let mut intent = provision_intent(StaticCredentialKind::ApiKey);
    intent
        .connector_release
        .get_or_insert_default()
        .release_id
        .get_or_insert_default()
        .value = "r".repeat(usize::try_from(MAX_STATIC_SUBMISSION_INTENT_BYTES).expect("intent bound") + 1);

    let result = fixture
        .sealer
        .seal_provision(&context(), &intent, StaticCredentialMaterial::api_key(API_KEY))
        .await;

    assert!(matches!(
        result,
        Err(StaticSubmissionSealError::Validation(
            StaticSubmissionValidationError::IntentTooLarge
        ))
    ));
}

#[test]
fn material_debug_never_contains_secret_bytes() {
    let api_key = StaticCredentialMaterial::api_key(API_KEY);
    let basic = StaticCredentialMaterial::basic(BASIC_USERNAME, BASIC_PASSWORD);

    let api_debug = format!("{api_key:?}");
    let basic_debug = format!("{basic:?}");

    assert!(!api_debug.contains("api-key-plaintext-marker"));
    assert!(!basic_debug.contains("basic-user-marker"));
    assert!(!basic_debug.contains("basic-password-marker"));
}

#[test]
fn custody_pin_rejects_a_non_curve_key() {
    assert!(matches!(
        CustodyXkeyPin::from_public_key("not-a-curve-key"),
        Err(CustodyXkeyPinError::PublicKey)
    ));
}
