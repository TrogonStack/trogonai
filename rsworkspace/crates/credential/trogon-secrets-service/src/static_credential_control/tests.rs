use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use buffa::{Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use nkeys::{KeyPair, XKey};
use trogon_credential_domain::RuntimeServiceId;
use trogon_decider_runtime::{InMemoryStore, ReadFrom, ReadStreamRequest, StreamRead};
use trogon_std::EpochClock;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionResourceName;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ConnectionOwner, ConnectorId, ConnectorReleaseId, ConnectorReleaseParent, ConnectorReleaseRef,
    CredentialBinding, CredentialRoleName, Digest, PrincipalId, ProjectOwner, ProjectResourceParent, ProviderAccount,
    ProviderAccountClaimId, ProviderSubjectKind, ProvisioningRef, connection_owner,
};
use trogonai_connections_proto::catalog::v1alpha1::{
    AuthenticationMethod, ConnectorDefinition, CredentialInjection, CredentialRoleDefinition, CredentialRoleKind,
    IdentityProbe, ProxyProfile, credential_injection,
};
use trogonai_connections_proto::connections::v1alpha1::AuthorizationRecord;
use trogonai_connections_proto::control::v1alpha1::{
    ControlAction, ControlMutation, ControlRequestId, ControlRequestPhase, ControlRequestRecord,
};
use trogonai_credential_broker_proto::material::v1alpha1::{
    ProvisionStaticConnectionIntent, ProvisionStaticConnectionRequest, ReplaceStaticCredentialIntent,
    ReplaceStaticCredentialRequest, StaticCandidateReservation, StaticCredentialSubmission,
    static_candidate_reservation, static_credential_submission,
};
use trogonai_credential_broker_proto::provisioning::v1alpha1::{
    QualificationStatus, QualifiedConnection, qualification_status,
};
use trogonai_credential_broker_proto::v1alpha1::{BasicCredential, StaticCredentialKind};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::{SecretRef, SecretVersionRef};
use zeroize::Zeroizing;

use super::reservation::{ReservationProof, candidate_secret_ref};
use super::*;
use crate::{RequesterXkey, TenantAccount};

const NOW: u64 = 1_800_000_000;
const REQUEST_ID: &str = "00000000-0000-4000-8000-000000000001";

#[derive(Default)]
struct FakeState {
    reservations: HashMap<String, Vec<u8>>,
    material_calls: usize,
    history_calls: usize,
    reserve_calls: usize,
    activate_calls: usize,
    replace_calls: usize,
    qualification_calls: usize,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone)]
struct FakeAuthority {
    tenant: NodeId,
    service: RuntimeServiceId,
    sender: RequesterXkey,
}

impl StaticManagementEdgeRegistry for FakeAuthority {
    async fn registered_edge(
        &self,
        caller: &StaticManagementCaller,
    ) -> Result<RegisteredStaticManagementEdge, StaticControlError> {
        if caller.service() != &self.service {
            return Err(StaticControlError::Denied);
        }
        Ok(RegisteredStaticManagementEdge::new(
            self.service.clone(),
            self.sender.clone(),
        ))
    }
}

impl StaticManagementOperatorAdmission for FakeAuthority {
    async fn admit(
        &self,
        _edge: &RegisteredStaticManagementEdge,
        _tenant_id: &NodeId,
        _operator_id: &PrincipalId,
        _project: &ProjectResourceParent,
    ) -> Result<(), StaticControlError> {
        Ok(())
    }
}

impl StaticTenantDirectory for FakeAuthority {
    async fn tenant_node(&self, _tenant: &TenantAccount) -> Result<NodeId, StaticControlError> {
        Ok(self.tenant.clone())
    }
}

#[derive(Clone)]
struct FakeOpener {
    plaintext: Arc<Mutex<Vec<u8>>>,
}

impl StaticSubmissionOpener for FakeOpener {
    async fn open(&self, _sealed: &[u8], _sender: &RequesterXkey) -> Result<Zeroizing<Vec<u8>>, StaticControlError> {
        Ok(Zeroizing::new(lock(&self.plaintext).clone()))
    }
}

#[derive(Clone)]
struct FakeCommitments {
    key: PrivateMaterialCommitmentKey,
}

impl StaticCommitmentKeys for FakeCommitments {
    async fn current(&self) -> Result<PrivateMaterialCommitmentKey, MaterialCommitmentKeyError> {
        Ok(self.key.clone())
    }

    async fn by_id(&self, id: u32) -> Result<PrivateMaterialCommitmentKey, MaterialCommitmentKeyError> {
        if id == self.key.id() {
            Ok(self.key.clone())
        } else {
            Err(MaterialCommitmentKeyError::NotFound)
        }
    }
}

#[derive(Clone, Default)]
struct FakeReservations {
    state: Arc<Mutex<FakeState>>,
    history: InMemoryStore,
}

impl StaticReservationStore for FakeReservations {
    type History = InMemoryStore;

    fn history(&self) -> &Self::History {
        &self.history
    }

    async fn create(&self, key: &str, value: Vec<u8>) -> Result<(), StaticReservationStoreError> {
        lock(&self.state).reservations.entry(key.to_owned()).or_insert(value);
        Ok(())
    }

    async fn load(&self, key: &str) -> Result<Option<Vec<u8>>, StaticReservationStoreError> {
        Ok(lock(&self.state).reservations.get(key).cloned())
    }
}

#[derive(Clone, Default)]
struct FakeMaterials {
    state: Arc<Mutex<FakeState>>,
}

impl StaticCandidateMaterial for FakeMaterials {
    async fn ensure(
        &self,
        _reservation: &StaticCandidateReservation,
        _material: &StaticMaterial,
        context: &StaticCandidateWrite,
    ) -> Result<SecretVersionRef, StaticCandidateMaterialError> {
        lock(&self.state).material_calls += 1;
        Ok(context.version.clone())
    }
}

#[derive(Clone, Default)]
struct FakeHistory {
    state: Arc<Mutex<FakeState>>,
}

impl StaticCredentialHistory for FakeHistory {
    async fn ensure_established(
        &self,
        _write: StaticCredentialHistoryWrite,
    ) -> Result<(), StaticCredentialHistoryError> {
        lock(&self.state).history_calls += 1;
        Ok(())
    }
}

#[derive(Clone)]
struct FakeReleases {
    release: ReviewedStaticRelease,
}

impl StaticReleaseReader for FakeReleases {
    async fn release(&self, _reference: &ConnectorReleaseRef) -> Result<ReviewedStaticRelease, StaticReleasePortError> {
        Ok(self.release.clone())
    }
}

#[derive(Clone, Default)]
struct FakeConnections {
    state: Arc<Mutex<FakeState>>,
    existing: Option<ExistingStaticConnection>,
}

impl StaticConnectionReader for FakeConnections {
    async fn load(
        &self,
        _connection_id: &ConnectionId,
        _parent: &ProjectResourceParent,
    ) -> Result<ExistingStaticConnection, StaticConnectionPortError> {
        self.existing.clone().ok_or(StaticConnectionPortError::Denied)
    }
}

impl StaticConnectionReserver for FakeConnections {
    async fn reserve(
        &self,
        _request: ReserveStaticConnection,
    ) -> Result<ReservedStaticConnection, StaticConnectionPortError> {
        lock(&self.state).reserve_calls += 1;
        Ok(ReservedStaticConnection { revision: 1 })
    }
}

impl StaticConnectionActivator for FakeConnections {
    async fn activate(&self, _request: ActivateStaticConnection) -> Result<(), StaticConnectionPortError> {
        lock(&self.state).activate_calls += 1;
        Ok(())
    }
}

impl StaticCredentialBindingReplacer for FakeConnections {
    async fn replace_bindings(&self, _request: ReplaceStaticBindings) -> Result<(), StaticConnectionPortError> {
        lock(&self.state).replace_calls += 1;
        Ok(())
    }
}

#[derive(Clone, Default)]
struct FakeQualification {
    state: Arc<Mutex<FakeState>>,
    binding_generation: u64,
}

impl StaticConnectionQualification for FakeQualification {
    async fn get(
        &self,
        _provisioning: &ProvisioningRef,
    ) -> Result<Option<QualificationStatus>, StaticQualificationError> {
        Ok(None)
    }

    async fn qualify(
        &self,
        provisioning: &ProvisioningRef,
        reservation: &StaticCandidateReservation,
    ) -> Result<QualificationStatus, StaticQualificationError> {
        lock(&self.state).qualification_calls += 1;
        let candidate = reservation
            .candidate
            .as_option()
            .cloned()
            .ok_or(StaticQualificationError::Integrity)?;
        let authorization = AuthorizationRecord {
            provider_account: MessageField::some(ProviderAccount::default()),
            account_claim_id: MessageField::some(ProviderAccountClaimId::default()),
            granted_authority: MessageField::some(Default::default()),
            bindings: vec![CredentialBinding {
                role: MessageField::some(CredentialRoleName {
                    value: "api".to_owned(),
                }),
                secret_ref: MessageField::some(candidate),
                binding_generation: self.binding_generation,
                borrowed: false,
            }],
            authorization_generation: 1,
            provisioning: MessageField::some(provisioning.clone()),
            ..Default::default()
        };
        Ok(QualificationStatus {
            provisioning: MessageField::some(provisioning.clone()),
            result: Some(qualification_status::Result::Qualified(Box::new(QualifiedConnection {
                authorization: MessageField::some(authorization),
                registry_epoch: 1,
                registry_revision: 1,
                valid_until: MessageField::some(Timestamp {
                    seconds: NOW as i64 + 60,
                    nanos: 0,
                    ..Default::default()
                }),
            }))),
        })
    }
}

#[derive(Clone)]
struct FakeClock;

impl EpochClock for FakeClock {
    fn system_time(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(NOW)
    }
}

struct Harness {
    service: StaticCredentialControlService<TestDeps>,
    state: Arc<Mutex<FakeState>>,
    opener: FakeOpener,
    request: ProvisionStaticConnectionRequest,
}

type TestDeps = StaticControlDependencies<
    FakeAuthority,
    FakeAuthority,
    FakeAuthority,
    FakeOpener,
    FakeCommitments,
    FakeReservations,
    FakeMaterials,
    FakeHistory,
    FakeReleases,
    FakeConnections,
    FakeQualification,
    FakeClock,
>;

fn harness(kind: StaticCredentialKind, material: StaticMaterial) -> Harness {
    harness_with(kind, material, None, 1)
}

fn harness_with(
    kind: StaticCredentialKind,
    material: StaticMaterial,
    existing: Option<ExistingStaticConnection>,
    qualification_binding_generation: u64,
) -> Harness {
    let state = Arc::new(Mutex::new(FakeState::default()));
    let tenant = NodeId {
        value: "tenant".to_owned(),
    };
    let service_id = RuntimeServiceId::new("management-edge").expect("service id");
    let sender_key = XKey::new();
    let sender = RequesterXkey::parse(&sender_key.public_key()).expect("sender xkey");
    let authority = FakeAuthority {
        tenant: tenant.clone(),
        service: service_id,
        sender,
    };
    let intent = ProvisionStaticConnectionIntent {
        parent: MessageField::some(project()),
        mutation: MessageField::some(ControlMutation {
            request_id: MessageField::some(trogonai_connections_proto::control::v1alpha1::ControlRequestId {
                value: REQUEST_ID.to_owned(),
            }),
            issued_at: MessageField::some(Timestamp {
                seconds: NOW as i64,
                nanos: 0,
                ..Default::default()
            }),
            expected_revision: None,
        }),
        connector_release: MessageField::some(release_ref()),
        kind: kind.into(),
    };
    let release = reviewed_release(kind);
    let submission = StaticCredentialSubmission {
        tenant_id: MessageField::some(tenant),
        operator_id: MessageField::some(PrincipalId {
            value: "operator".to_owned(),
        }),
        action: Some(static_credential_submission::Action::Provision(Box::new(
            intent.clone(),
        ))),
        material: Some(match &material {
            StaticMaterial::ApiKey(bytes) => static_credential_submission::Material::ApiKey(bytes.to_vec()),
            StaticMaterial::Basic { username, password } => {
                static_credential_submission::Material::Basic(Box::new(BasicCredential {
                    username: username.to_vec(),
                    password: password.to_vec(),
                }))
            }
        }),
    };
    let opener = FakeOpener {
        plaintext: Arc::new(Mutex::new(submission.encode_to_vec())),
    };
    let service = StaticCredentialControlService::new(StaticControlDependencies::new(
        authority.clone(),
        authority.clone(),
        authority,
        opener.clone(),
        FakeCommitments {
            key: PrivateMaterialCommitmentKey::new(7, [3u8; 32]).expect("commitment key"),
        },
        FakeReservations {
            state: Arc::clone(&state),
            history: InMemoryStore::new(),
        },
        FakeMaterials {
            state: Arc::clone(&state),
        },
        FakeHistory {
            state: Arc::clone(&state),
        },
        FakeReleases { release },
        FakeConnections {
            state: Arc::clone(&state),
            existing,
        },
        FakeQualification {
            state: Arc::clone(&state),
            binding_generation: qualification_binding_generation,
        },
        FakeClock,
    ))
    .expect("service");
    let request = ProvisionStaticConnectionRequest {
        intent: MessageField::some(intent),
        xkey_sealed_submission: vec![1, 2, 3],
    };
    Harness {
        service,
        state,
        opener,
        request,
    }
}

fn reviewed_release(kind: StaticCredentialKind) -> ReviewedStaticRelease {
    ReviewedStaticRelease {
        reference: release_ref(),
        standing: trogonai_connections_proto::catalog::v1alpha1::ConnectorReleaseStanding::Published,
        definition: release_definition(kind),
    }
}

fn existing_static(release: &ReviewedStaticRelease) -> ExistingStaticConnection {
    let old_secret = SecretRef { id: "b".repeat(43) };
    let role = CredentialRoleName {
        value: "api".to_owned(),
    };
    let configuration = super::service::static_configuration(
        &release.reference,
        ProviderSubjectKind::User,
        StaticCredentialKind::ApiKey,
    )
    .expect("configuration");
    ExistingStaticConnection {
        connection_id: ConnectionId {
            value: "connection".to_owned(),
        },
        revision: 1,
        kind: StaticCredentialKind::ApiKey,
        role: role.clone(),
        release: release.clone(),
        owner: ConnectionOwner {
            owner: Some(connection_owner::Owner::Project(Box::new(ProjectOwner {
                project_id: MessageField::some(ProjectId {
                    value: "project".to_owned(),
                }),
            }))),
        },
        configuration,
        authorization: AuthorizationRecord {
            provider_account: MessageField::some(ProviderAccount::default()),
            account_claim_id: MessageField::some(ProviderAccountClaimId::default()),
            granted_authority: MessageField::some(Default::default()),
            bindings: vec![CredentialBinding {
                role: MessageField::some(role),
                secret_ref: MessageField::some(old_secret),
                binding_generation: 1,
                borrowed: false,
            }],
            authorization_generation: 1,
            ..Default::default()
        },
    }
}

fn project() -> ProjectResourceParent {
    ProjectResourceParent {
        project_id: MessageField::some(ProjectId {
            value: "project".to_owned(),
        }),
    }
}

fn release_ref() -> ConnectorReleaseRef {
    ConnectorReleaseRef {
        release_id: MessageField::some(ConnectorReleaseId {
            value: "release".to_owned(),
        }),
        definition_digest: MessageField::some(Digest {
            algorithm: "sha256".to_owned(),
            value: vec![0; 32],
        }),
        resource_parent: MessageField::some(ConnectorReleaseParent {
            connector_id: MessageField::some(ConnectorId {
                value: "connector".to_owned(),
            }),
        }),
    }
}

fn release_definition(kind: StaticCredentialKind) -> ConnectorDefinition {
    let (method, role_kind) = match kind {
        StaticCredentialKind::ApiKey => (AuthenticationMethod::ApiKey, CredentialRoleKind::ApiKey),
        StaticCredentialKind::Basic => (AuthenticationMethod::Basic, CredentialRoleKind::BasicCredential),
        _ => panic!("test kind"),
    };
    ConnectorDefinition {
        authentication_methods: vec![method.into()],
        credential_roles: vec![CredentialRoleDefinition {
            role: MessageField::some(CredentialRoleName {
                value: "api".to_owned(),
            }),
            kind: role_kind.into(),
            authentication_method: method.into(),
        }],
        proxy: MessageField::some(ProxyProfile {
            credential_injections: vec![CredentialInjection {
                role: MessageField::some(CredentialRoleName {
                    value: "api".to_owned(),
                }),
                placement: Some(match kind {
                    StaticCredentialKind::Basic => credential_injection::Placement::Basic(Box::default()),
                    _ => credential_injection::Placement::Bearer(Box::default()),
                }),
            }],
            ..Default::default()
        }),
        identity_probe: MessageField::some(IdentityProbe {
            subject_kind: ProviderSubjectKind::User.into(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn service_caller() -> StaticManagementCaller {
    let account = KeyPair::new_account();
    let tenant = account.public_key();
    let subject =
        format!("{tenant}.secrets.v1.service.management-edge.StaticCredentialControlService.ProvisionStaticConnection");
    StaticManagementRoute::parse(&subject).expect("route").caller
}

#[tokio::test]
async fn api_key_provisioning_commits_and_exact_retry_does_not_write_again() {
    let harness = harness(
        StaticCredentialKind::ApiKey,
        StaticMaterial::api_key(b"secret-key".to_vec()).expect("material"),
    );
    let caller = service_caller();
    let first = harness
        .service
        .provision_static_connection(caller.clone(), harness.request.clone())
        .await
        .expect("provision");
    assert_eq!(
        first.receipt.as_option().map(|receipt| receipt.phase.as_known()),
        Some(Some(ControlRequestPhase::Committed))
    );
    {
        let state = lock(&harness.state);
        assert_eq!(state.material_calls, 1);
        assert_eq!(state.history_calls, 1);
        assert_eq!(state.reserve_calls, 1);
        assert_eq!(state.activate_calls, 1);
    }

    let mut resealed = harness.request.clone();
    resealed.xkey_sealed_submission = vec![9, 8, 7];
    let second = harness
        .service
        .provision_static_connection(caller, resealed)
        .await
        .expect("retry");
    assert_eq!(first, second);
    let state = lock(&harness.state);
    assert_eq!(state.material_calls, 1);
    assert_eq!(state.history_calls, 1);
    assert_eq!(state.reserve_calls, 1);
    assert_eq!(state.activate_calls, 1);
}

#[tokio::test]
async fn legacy_static_receipt_is_imported_on_authenticated_retry_without_writing_material() {
    let material = StaticMaterial::api_key(b"fixture-legacy-material".to_vec()).expect("material");
    let harness = harness(StaticCredentialKind::ApiKey, material.clone());
    let intent = harness.request.intent.as_option().cloned().expect("intent");
    let tenant = NodeId {
        value: "tenant".to_owned(),
    };
    let operator = PrincipalId {
        value: "operator".to_owned(),
    };
    let action = StaticAction::Provision(intent.clone());
    let key = StaticReservationKey::new(tenant.clone(), operator.clone(), "project", &action, REQUEST_ID);
    let connection = ConnectionResourceName {
        resource_parent: MessageField::some(project()),
        connection_id: MessageField::some(ConnectionId {
            value: key.connection_id(),
        }),
    };
    let reservation = StaticCandidateReservation {
        tenant_id: MessageField::some(tenant),
        operator_id: MessageField::some(operator),
        connection: MessageField::some(connection.clone()),
        candidate: MessageField::some(candidate_secret_ref().expect("candidate")),
        action: Some(static_candidate_reservation::Action::Provision(Box::new(intent))),
    };
    let receipt = ControlRequestRecord {
        request_id: MessageField::some(ControlRequestId {
            value: REQUEST_ID.to_owned(),
        }),
        action: ControlAction::ProvisionStaticConnection.into(),
        phase: ControlRequestPhase::Committed.into(),
        accepted_at: MessageField::some(Timestamp {
            seconds: NOW as i64,
            ..Default::default()
        }),
        connection: MessageField::some(connection),
        resource_parent: MessageField::some(project()),
        ..Default::default()
    };
    let commitment_key = PrivateMaterialCommitmentKey::new(7, [3u8; 32]).expect("fixture commitment key");
    let commitment = PrivateMaterialCommitment::new(
        &commitment_key,
        &CommitmentInput {
            reservation: &reservation,
            material: &material,
        },
    );
    let old_record = serde_json::to_vec(&serde_json::json!({
        "format_version": 1,
        "reservation": reservation.encode_to_vec(),
        "commitment_key_id": commitment.key_id,
        "commitment": commitment.mac,
        "receipt": receipt.encode_to_vec(),
        "state": "Settled",
    }))
    .expect("legacy encoding");
    lock(&harness.state)
        .reservations
        .insert(key.storage_key(), old_record.clone());

    for _ in 0..2 {
        let response = harness
            .service
            .provision_static_connection(service_caller(), harness.request.clone())
            .await
            .expect("legacy retry");
        assert_eq!(response.receipt.as_option(), Some(&receipt));
    }
    let state = lock(&harness.state);
    assert_eq!(state.material_calls, 0);
    assert!(state.reservations.get(&key.storage_key()) == Some(&old_record));
}

#[tokio::test]
async fn changed_material_conflicts_with_the_accepted_commitment() {
    let harness = harness(
        StaticCredentialKind::ApiKey,
        StaticMaterial::api_key(b"first".to_vec()).expect("material"),
    );
    let caller = service_caller();
    harness
        .service
        .provision_static_connection(caller.clone(), harness.request.clone())
        .await
        .expect("first");
    let changed = StaticCredentialSubmission {
        tenant_id: MessageField::some(NodeId {
            value: "tenant".to_owned(),
        }),
        operator_id: MessageField::some(PrincipalId {
            value: "operator".to_owned(),
        }),
        action: Some(static_credential_submission::Action::Provision(Box::new(
            harness.request.intent.as_option().cloned().expect("intent"),
        ))),
        material: Some(static_credential_submission::Material::ApiKey(b"changed".to_vec())),
    };
    *lock(&harness.opener.plaintext) = changed.encode_to_vec();
    assert_eq!(
        harness
            .service
            .provision_static_connection(caller, harness.request.clone())
            .await,
        Err(StaticControlError::Conflict)
    );
}

#[tokio::test]
async fn basic_is_refused_before_any_candidate_write() {
    let harness = harness(
        StaticCredentialKind::Basic,
        StaticMaterial::basic(b"user".to_vec(), b"password".to_vec()).expect("basic"),
    );
    let response = harness
        .service
        .provision_static_connection(service_caller(), harness.request.clone())
        .await
        .expect("response");
    let receipt = response.receipt.as_option().expect("receipt");
    assert_eq!(receipt.phase.as_known(), Some(ControlRequestPhase::Failed));
    assert_eq!(
        receipt.failure.as_option().map(|failure| failure.reason.as_known()),
        Some(Some(
            trogonai_connections_proto::control::v1alpha1::ControlFailureReason::UnsupportedMethod
        ))
    );
    let state = lock(&harness.state);
    assert_eq!(state.material_calls, 0);
    assert_eq!(state.history_calls, 0);
    assert_eq!(state.reserve_calls, 0);
}

#[tokio::test]
async fn replacement_reserves_a_fresh_candidate_and_replaces_only_that_binding() {
    let release = reviewed_release(StaticCredentialKind::ApiKey);
    let existing = existing_static(&release);
    let harness = harness_with(
        StaticCredentialKind::ApiKey,
        StaticMaterial::api_key(b"new-key".to_vec()).expect("material"),
        Some(existing.clone()),
        2,
    );
    let intent = ReplaceStaticCredentialIntent {
        resource: MessageField::some(ConnectionResourceName {
            resource_parent: MessageField::some(project()),
            connection_id: MessageField::some(ConnectionId {
                value: "connection".to_owned(),
            }),
        }),
        mutation: MessageField::some(ControlMutation {
            request_id: MessageField::some(trogonai_connections_proto::control::v1alpha1::ControlRequestId {
                value: REQUEST_ID.to_owned(),
            }),
            issued_at: MessageField::some(Timestamp {
                seconds: NOW as i64,
                nanos: 0,
                ..Default::default()
            }),
            expected_revision: Some(1),
        }),
    };
    let submission = StaticCredentialSubmission {
        tenant_id: MessageField::some(NodeId {
            value: "tenant".to_owned(),
        }),
        operator_id: MessageField::some(PrincipalId {
            value: "operator".to_owned(),
        }),
        action: Some(static_credential_submission::Action::Replace(Box::new(intent.clone()))),
        material: Some(static_credential_submission::Material::ApiKey(b"new-key".to_vec())),
    };
    *lock(&harness.opener.plaintext) = submission.encode_to_vec();
    let request = ReplaceStaticCredentialRequest {
        intent: MessageField::some(intent),
        xkey_sealed_submission: vec![4, 5, 6],
    };
    let response = harness
        .service
        .replace_static_credential(service_caller(), request.clone())
        .await
        .expect("replace");
    assert_eq!(
        response.receipt.as_option().map(|receipt| receipt.phase.as_known()),
        Some(Some(ControlRequestPhase::Committed))
    );
    {
        let state = lock(&harness.state);
        assert_eq!(state.material_calls, 1);
        assert_eq!(state.history_calls, 1);
        assert_eq!(state.replace_calls, 1);
        assert_eq!(state.reserve_calls, 0);
        assert_eq!(state.activate_calls, 0);
    }

    let retry = harness
        .service
        .replace_static_credential(service_caller(), request)
        .await
        .expect("retry");
    assert_eq!(response, retry);
    assert_eq!(lock(&harness.state).replace_calls, 1);
}

#[tokio::test]
async fn static_candidate_reservation_replays_decider_history_after_private_proof_write() {
    let server = trogon_nats::test_support::JetStreamTestServer::start().await;
    let jetstream = server.jetstream().await;
    let bucket = jetstream
        .create_key_value(async_nats::jetstream::kv::Config {
            bucket: STATIC_RESERVATION_BUCKET.to_owned(),
            history: 3,
            ..Default::default()
        })
        .await
        .expect("provision reservation bucket");
    let store = JetStreamStaticReservationStore::open(&jetstream)
        .await
        .expect("open reservation bucket");
    let ledger = StaticReservationLedger::new(store.clone());
    let tenant_id = NodeId {
        value: "tenant".to_owned(),
    };
    let operator_id = PrincipalId {
        value: "operator".to_owned(),
    };
    let intent = ProvisionStaticConnectionIntent {
        parent: MessageField::some(project()),
        connector_release: MessageField::some(release_ref()),
        kind: StaticCredentialKind::ApiKey.into(),
        mutation: MessageField::some(ControlMutation {
            request_id: MessageField::some(trogonai_connections_proto::control::v1alpha1::ControlRequestId {
                value: REQUEST_ID.to_owned(),
            }),
            issued_at: MessageField::some(Timestamp {
                seconds: NOW as i64,
                ..Default::default()
            }),
            expected_revision: None,
        }),
    };
    let key = StaticReservationKey::new(
        tenant_id.clone(),
        operator_id.clone(),
        "project",
        &StaticAction::Provision(intent.clone()),
        REQUEST_ID,
    );
    let commitment_key = PrivateMaterialCommitmentKey::new(1, [9u8; 32]).expect("fixture commitment key");
    let reservation = StaticCandidateReservation {
        tenant_id: MessageField::some(tenant_id),
        operator_id: MessageField::some(operator_id),
        connection: MessageField::some(ConnectionResourceName {
            resource_parent: MessageField::some(project()),
            connection_id: MessageField::some(ConnectionId {
                value: key.connection_id(),
            }),
        }),
        candidate: MessageField::some(candidate_secret_ref().expect("candidate")),
        action: Some(static_candidate_reservation::Action::Provision(Box::new(intent))),
    };
    let material = StaticMaterial::api_key(b"fixture-material".to_vec()).expect("fixture material");
    let commitment = PrivateMaterialCommitment::new(
        &commitment_key,
        &CommitmentInput {
            reservation: &reservation,
            material: &material,
        },
    );
    let mut receipt = trogonai_connections_proto::control::v1alpha1::ControlRequestRecord {
        phase: ControlRequestPhase::Accepted.into(),
        ..Default::default()
    };
    let reserved_candidate = reservation.candidate.clone();
    let proposed = ReservationProof::new(reservation.clone(), commitment.clone());
    ledger
        .prepare_proof(&key, proposed)
        .await
        .expect("persist private proof");
    let stream_id = key.storage_key();
    let events = || {
        store.history().read_stream(ReadStreamRequest {
            stream_id: &stream_id,
            from: ReadFrom::Beginning,
        })
    };
    assert!(events().await.expect("read history").events.is_empty());

    let reopened = JetStreamStaticReservationStore::open(&jetstream)
        .await
        .expect("reopen after proof write");
    let ledger = StaticReservationLedger::new(reopened);
    let mut proposed = reservation;
    proposed.candidate = MessageField::some(candidate_secret_ref().expect("new candidate proposal"));
    let proof = ledger
        .prepare_proof(&key, ReservationProof::new(proposed, commitment))
        .await
        .expect("recover original proof");
    assert_eq!(proof.reservation.candidate, reserved_candidate);
    let original_proof = store.load(&stream_id).await.expect("read proof");

    let accepted = ledger
        .reserve(&key, &proof, receipt.clone())
        .await
        .expect("reserve candidate SecretRef");
    assert_eq!(accepted.record.state, ReservationState::Accepted);
    bucket
        .put("unrelated-request", "interleaved-write".into())
        .await
        .expect("interleave another key");
    let ReservationClaim::Claimed(claimed) = ledger
        .claim(&key, &accepted, b"fixture-owner", NOW as i64, 30)
        .await
        .expect("claim reservation")
    else {
        panic!("expected the first claim to succeed");
    };
    let in_progress = ledger
        .reserve(&key, &proof, receipt.clone())
        .await
        .expect("read claimed record");
    assert!(matches!(in_progress.record.state, ReservationState::InProgress { .. }));
    assert_eq!(in_progress.revision, claimed.revision);
    receipt.phase = ControlRequestPhase::Committed.into();
    ledger
        .settle(&key, &claimed, b"fixture-owner", receipt.clone())
        .await
        .expect("settle reservation");
    let settled = ledger
        .reserve(&key, &proof, receipt)
        .await
        .expect("retry the same reservation");
    assert_eq!(settled.record.state, ReservationState::Settled);
    assert_eq!(
        settled.record.receipt.phase.as_known(),
        Some(ControlRequestPhase::Committed)
    );
    assert!(settled.record.reservation.candidate == accepted.record.reservation.candidate);
    assert!(settled.revision > claimed.revision && claimed.revision > accepted.revision);
    assert!(store.load(&stream_id).await.expect("read final proof") == original_proof);
    let recorded = events().await.expect("replay");
    assert_eq!(
        recorded
            .events
            .iter()
            .filter_map(|record| record.event.r#type.rsplit('.').next())
            .collect::<Vec<_>>(),
        [
            "StaticReservationAccepted",
            "StaticReservationClaimed",
            "StaticReservationSettled"
        ],
    );
    bucket
        .delete(format!("static-control.{stream_id}"))
        .await
        .expect("simulate missing private proof");
    assert!(matches!(
        ledger.prepare_proof(&key, proof).await,
        Err(StaticReservationStoreError::Unavailable)
    ));
    let observed = serde_json::json!({
        "storage": "JetStream event stream",
        "revisions": [
            {"revision": accepted.revision.as_u64(), "state": "Accepted"},
            {"revision": in_progress.revision.as_u64(), "state": "InProgress"},
            {"revision": settled.revision.as_u64(), "state": "Settled"},
        ],
        "retry": "Existing reservation and same candidate SecretRef",
    });
    println!("STATIC_RESERVATION_LEDGER {observed}");
}

#[test]
fn fresh_seals_keep_the_private_commitment_and_changed_material_breaks_it() {
    let key = PrivateMaterialCommitmentKey::new(1, [9u8; 32]).expect("key");
    let material = StaticMaterial::api_key(b"same".to_vec()).expect("material");
    let reservation = StaticCandidateReservation {
        tenant_id: MessageField::some(NodeId {
            value: "tenant".to_owned(),
        }),
        operator_id: MessageField::some(PrincipalId {
            value: "operator".to_owned(),
        }),
        action: Some(static_candidate_reservation::Action::Provision(Box::default())),
        ..Default::default()
    };
    let input = CommitmentInput {
        reservation: &reservation,
        material: &material,
    };
    let first = PrivateMaterialCommitment::new(&key, &input);
    let second = PrivateMaterialCommitment::new(&key, &input);
    assert_eq!(first, second);
    assert!(second.verify(&key, &input));

    let changed = StaticMaterial::api_key(b"other".to_vec()).expect("material");
    let changed_input = CommitmentInput {
        material: &changed,
        ..input
    };
    assert!(!second.verify(&key, &changed_input));
}

#[test]
fn route_requires_the_service_scoped_reply_inbox() {
    let tenant = KeyPair::new_account().public_key();
    let subject =
        format!("{tenant}.secrets.v1.service.management-edge.StaticCredentialControlService.ProvisionStaticConnection");
    let route = StaticManagementRoute::parse(&subject).expect("route");
    let reply: async_nats::Subject = format!("_INBOX.{tenant}.service.management-edge.nonce.1").into();
    assert!(route.scoped_reply(&reply).is_some());
    let wrong: async_nats::Subject = format!("_INBOX.{tenant}.service.other.nonce.1").into();
    assert!(route.scoped_reply(&wrong).is_none());
}
