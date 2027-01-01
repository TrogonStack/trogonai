use std::str::FromStr;

use buffa::{Message, MessageField};
use buffa_types::google::protobuf::Timestamp;
use sha2::{Digest as _, Sha256};
use trogon_credential_domain::AuditCorrelationId;
use trogon_std::EpochClock;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionResourceName;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    ConnectionId, ConnectionOwner, ConnectionRef, ConnectorReleaseRef, CredentialBinding, CredentialOperationId,
    CredentialRoleName, Digest, ProjectResourceParent, ProviderSubjectKind, ProvisioningRef,
};
use trogonai_connections_proto::connections::v1alpha1::{
    ApiCredentialAuthentication, Authentication, BasicAuthentication, CommittedConfiguration, ConnectionConfiguration,
    authentication,
};
use trogonai_connections_proto::control::v1alpha1::{
    ControlAction, ControlFailure, ControlFailureReason, ControlMutation, ControlRequestId, ControlRequestPhase,
    ControlRequestRecord,
};
use trogonai_credential_broker_proto::material::v1alpha1::{
    ProvisionStaticConnectionRequest, ProvisionStaticConnectionResponse, ReplaceStaticCredentialRequest,
    ReplaceStaticCredentialResponse, StaticCandidateReservation, static_candidate_reservation,
    static_credential_submission,
};
use trogonai_credential_broker_proto::v1alpha1::StaticCredentialKind;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;

use super::reservation::{ReservationProof, candidate_secret_ref};
use super::{
    AdmittedStaticCredential, AdmittedStaticRequest, CommitmentInput, MaterialCommitmentKeyError,
    PrivateMaterialCommitment, ReservationEntry, StaticAction, StaticCandidateMaterial, StaticCommitmentKeys,
    StaticConnectionActivator, StaticConnectionPortError, StaticConnectionQualification, StaticConnectionReader,
    StaticConnectionReserver, StaticControlError, StaticControlMethod, StaticCredentialBindingReplacer,
    StaticCredentialHistory, StaticManagementCaller, StaticManagementEdgeRegistry, StaticManagementOperatorAdmission,
    StaticMaterial, StaticReleaseReader, StaticReservationKey, StaticReservationLedger, StaticReservationStore,
    StaticSubmissionOpener, StaticTenantDirectory,
};

mod commit;
mod provision;
mod replace;

/// The custody ports needed by the static-control service.
pub struct StaticControlDependencies<E, O, T, X, K, S, M, H, R, C, Q, L> {
    pub edges: E,
    pub operators: O,
    pub tenants: T,
    pub opener: X,
    pub commitments: K,
    pub reservations: S,
    pub materials: M,
    pub history: H,
    pub releases: R,
    pub connections: C,
    pub qualification: Q,
    pub clock: L,
}

impl<E, O, T, X, K, S, M, H, R, C, Q, L> StaticControlDependencies<E, O, T, X, K, S, M, H, R, C, Q, L> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        edges: E,
        operators: O,
        tenants: T,
        opener: X,
        commitments: K,
        reservations: S,
        materials: M,
        history: H,
        releases: R,
        connections: C,
        qualification: Q,
        clock: L,
    ) -> Self {
        Self {
            edges,
            operators,
            tenants,
            opener,
            commitments,
            reservations,
            materials,
            history,
            releases,
            connections,
            qualification,
            clock,
        }
    }
}

pub trait StaticControlDependencyProvider {
    type Edges: StaticManagementEdgeRegistry;
    type Operators: StaticManagementOperatorAdmission;
    type Tenants: StaticTenantDirectory;
    type Opener: StaticSubmissionOpener;
    type Commitments: StaticCommitmentKeys;
    type Reservations: StaticReservationStore;
    type Materials: StaticCandidateMaterial;
    type History: StaticCredentialHistory;
    type Releases: StaticReleaseReader;
    type Connections: StaticConnectionReader
        + StaticConnectionReserver
        + StaticConnectionActivator
        + StaticCredentialBindingReplacer;
    type Qualification: StaticConnectionQualification;
    type Clock: EpochClock;

    fn edges(&self) -> &Self::Edges;
    fn operators(&self) -> &Self::Operators;
    fn tenants(&self) -> &Self::Tenants;
    fn opener(&self) -> &Self::Opener;
    fn commitments(&self) -> &Self::Commitments;
    fn reservations(&self) -> &Self::Reservations;
    fn materials(&self) -> &Self::Materials;
    fn history(&self) -> &Self::History;
    fn releases(&self) -> &Self::Releases;
    fn connections(&self) -> &Self::Connections;
    fn qualification(&self) -> &Self::Qualification;
    fn clock(&self) -> &Self::Clock;
}

impl<E, O, T, X, K, S, M, H, R, C, Q, L> StaticControlDependencyProvider
    for StaticControlDependencies<E, O, T, X, K, S, M, H, R, C, Q, L>
where
    E: StaticManagementEdgeRegistry,
    O: StaticManagementOperatorAdmission,
    T: StaticTenantDirectory,
    X: StaticSubmissionOpener,
    K: StaticCommitmentKeys,
    S: StaticReservationStore,
    M: StaticCandidateMaterial,
    H: StaticCredentialHistory,
    R: StaticReleaseReader,
    C: StaticConnectionReader + StaticConnectionReserver + StaticConnectionActivator + StaticCredentialBindingReplacer,
    Q: StaticConnectionQualification,
    L: EpochClock,
{
    type Edges = E;
    type Operators = O;
    type Tenants = T;
    type Opener = X;
    type Commitments = K;
    type Reservations = S;
    type Materials = M;
    type History = H;
    type Releases = R;
    type Connections = C;
    type Qualification = Q;
    type Clock = L;

    fn edges(&self) -> &Self::Edges {
        &self.edges
    }
    fn operators(&self) -> &Self::Operators {
        &self.operators
    }
    fn tenants(&self) -> &Self::Tenants {
        &self.tenants
    }
    fn opener(&self) -> &Self::Opener {
        &self.opener
    }
    fn commitments(&self) -> &Self::Commitments {
        &self.commitments
    }
    fn reservations(&self) -> &Self::Reservations {
        &self.reservations
    }
    fn materials(&self) -> &Self::Materials {
        &self.materials
    }
    fn history(&self) -> &Self::History {
        &self.history
    }
    fn releases(&self) -> &Self::Releases {
        &self.releases
    }
    fn connections(&self) -> &Self::Connections {
        &self.connections
    }
    fn qualification(&self) -> &Self::Qualification {
        &self.qualification
    }
    fn clock(&self) -> &Self::Clock {
        &self.clock
    }
}

pub struct StaticCredentialControlService<D: StaticControlDependencyProvider> {
    deps: D,
    reservations: StaticReservationLedger<D::Reservations>,
    wire: super::StaticControlWire,
}

impl<D> StaticCredentialControlService<D>
where
    D: StaticControlDependencyProvider,
{
    pub fn new(deps: D) -> Result<Self, super::wire::StaticControlWireError> {
        let reservations = StaticReservationLedger::new(deps.reservations().clone());
        Ok(Self {
            deps,
            reservations,
            wire: super::StaticControlWire::new()?,
        })
    }

    pub async fn provision_static_connection(
        &self,
        caller: StaticManagementCaller,
        request: ProvisionStaticConnectionRequest,
    ) -> Result<ProvisionStaticConnectionResponse, StaticControlError> {
        let intent = request
            .intent
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Malformed)?;
        let action = StaticAction::Provision(intent);
        let admitted = self
            .admit(
                caller,
                StaticControlMethod::ProvisionStaticConnection,
                action.clone(),
                &request.xkey_sealed_submission,
            )
            .await?;
        let mut prepared = self.prepare(admitted, &action).await?;
        let receipt = self.provision_receipt(&mut prepared).await?;
        Ok(ProvisionStaticConnectionResponse {
            receipt: MessageField::some(receipt),
        })
    }

    pub async fn replace_static_credential(
        &self,
        caller: StaticManagementCaller,
        request: ReplaceStaticCredentialRequest,
    ) -> Result<ReplaceStaticCredentialResponse, StaticControlError> {
        let intent = request
            .intent
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Malformed)?;
        let action = StaticAction::Replace(intent);
        let admitted = self
            .admit(
                caller,
                StaticControlMethod::ReplaceStaticCredential,
                action.clone(),
                &request.xkey_sealed_submission,
            )
            .await?;
        let mut prepared = self.prepare(admitted, &action).await?;
        let receipt = self.replace_receipt(&mut prepared).await?;
        Ok(ReplaceStaticCredentialResponse {
            receipt: MessageField::some(receipt),
        })
    }

    async fn admit(
        &self,
        caller: StaticManagementCaller,
        method: StaticControlMethod,
        action: StaticAction,
        sealed: &[u8],
    ) -> Result<AdmittedStaticRequest, StaticControlError> {
        validate_action_shape(&action, method)?;
        if sealed.is_empty() || sealed.len() > super::MAX_SEALED_SUBMISSION_BYTES {
            return Err(StaticControlError::Malformed);
        }
        let edge = self.deps.edges().registered_edge(&caller).await?;
        if edge.service() != caller.service() {
            return Err(StaticControlError::Denied);
        }
        let tenant_id = self.deps.tenants().tenant_node(caller.tenant()).await?;
        let opened = self.deps.opener().open(sealed, edge.sender_xkey()).await?;
        let submission = self.wire.decode_submission(&opened)?;
        if submission.tenant_id.as_option() != Some(&tenant_id) {
            return Err(StaticControlError::Denied);
        }
        let operator_id = submission
            .operator_id
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Denied)?;
        let inner_action = match submission.action.as_ref() {
            Some(static_credential_submission::Action::Provision(intent)) => {
                StaticAction::Provision((**intent).clone())
            }
            Some(static_credential_submission::Action::Replace(intent)) => StaticAction::Replace((**intent).clone()),
            None => return Err(StaticControlError::Malformed),
        };
        if inner_action != action {
            return Err(StaticControlError::Denied);
        }
        let project = action_project(&action)?.clone();
        self.deps
            .operators()
            .admit(&edge, &tenant_id, &operator_id, &project)
            .await?;
        let material = match submission.material {
            Some(static_credential_submission::Material::ApiKey(bytes)) => {
                StaticMaterial::api_key(bytes).map_err(|_| StaticControlError::Malformed)?
            }
            Some(static_credential_submission::Material::Basic(basic)) => {
                StaticMaterial::basic(basic.username.clone(), basic.password.clone())
                    .map_err(|_| StaticControlError::Malformed)?
            }
            None => return Err(StaticControlError::Malformed),
        };
        if let StaticAction::Provision(intent) = &action {
            let kind = intent.kind.as_known().ok_or(StaticControlError::Malformed)?;
            if kind != material.kind() {
                return Err(StaticControlError::Denied);
            }
        }
        Ok(AdmittedStaticRequest {
            tenant_id,
            operator_id,
            project,
            action,
            material,
        })
    }

    async fn prepare(
        &self,
        admitted: AdmittedStaticRequest,
        action: &StaticAction,
    ) -> Result<PreparedRequest, StaticControlError> {
        let request_id = action_request_id(action)?.to_owned();
        let project_id = project_id(&admitted.project)?.to_owned();
        let key = StaticReservationKey::new(
            admitted.tenant_id.clone(),
            admitted.operator_id.clone(),
            project_id,
            action,
            request_id.clone(),
        );
        let commitment_key = self
            .deps
            .commitments()
            .current()
            .await
            .map_err(|_| StaticControlError::Unavailable)?;
        let candidate = candidate_secret_ref().map_err(|_| StaticControlError::Unavailable)?;
        let connection_id = ConnectionId {
            value: match action {
                StaticAction::Provision(_) => key.connection_id(),
                StaticAction::Replace(intent) => intent
                    .resource
                    .as_option()
                    .and_then(|resource| resource.connection_id.as_option())
                    .map(|id| id.value.clone())
                    .ok_or(StaticControlError::Malformed)?,
            },
        };
        let reservation = build_reservation(&admitted, action, candidate, &connection_id)?;
        let commitment = PrivateMaterialCommitment::new(
            &commitment_key,
            &CommitmentInput {
                reservation: &reservation,
                material: &admitted.material,
            },
        );
        let proof = self
            .reservations
            .prepare_proof(&key, ReservationProof::new(reservation, commitment))
            .await
            .map_err(|_| StaticControlError::Unavailable)?;
        let commitment_key =
            self.deps
                .commitments()
                .by_id(proof.commitment.key_id)
                .await
                .map_err(|error| match error {
                    MaterialCommitmentKeyError::NotFound => StaticControlError::Conflict,
                    _ => StaticControlError::Unavailable,
                })?;
        if !proof.commitment.verify(
            &commitment_key,
            &CommitmentInput {
                reservation: &proof.reservation,
                material: &admitted.material,
            },
        ) || !reservation_matches(&proof.reservation, &admitted, action, &connection_id)
        {
            return Err(StaticControlError::Conflict);
        }
        let accepted_receipt = receipt(
            &request_id,
            action,
            ControlRequestPhase::Accepted,
            &reservation_connection(&proof.reservation)?,
            &admitted.project,
            self.now_seconds()?,
            None,
        )?;
        let entry = self
            .reservations
            .reserve(&key, &proof, accepted_receipt)
            .await
            .map_err(|_| StaticControlError::Unavailable)?;
        let issued_in_window = proof.is_legacy() || issuance_window(action, &entry.record.receipt);
        Ok(PreparedRequest {
            admitted,
            action: action.clone(),
            key,
            entry,
            issued_in_window,
        })
    }

    fn now_seconds(&self) -> Result<i64, StaticControlError> {
        let duration = self
            .deps
            .clock()
            .system_time()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| StaticControlError::Internal)?;
        i64::try_from(duration.as_secs()).map_err(|_| StaticControlError::Internal)
    }
}

fn issuance_window(action: &StaticAction, receipt: &ControlRequestRecord) -> bool {
    let (Ok(issued), Some(accepted_at)) = (action_issued_at(action), receipt.accepted_at.as_option()) else {
        return false;
    };
    let accepted = accepted_at.seconds;
    (accepted.saturating_sub(ISSUANCE_WINDOW_PAST_SECONDS)..=accepted.saturating_add(ISSUANCE_WINDOW_FUTURE_SECONDS))
        .contains(&issued)
}

struct PreparedRequest {
    admitted: AdmittedStaticRequest,
    action: StaticAction,
    key: StaticReservationKey,
    entry: ReservationEntry,
    issued_in_window: bool,
}

struct QualifiedAuthorization {
    authorization: trogonai_connections_proto::connections::v1alpha1::AuthorizationRecord,
}

enum QualificationStep {
    Qualified(Box<QualifiedAuthorization>),
    Pending,
    OutcomeUnknown,
    Failed,
}

fn terminal_receipt(prepared: &PreparedRequest) -> Result<Option<ControlRequestRecord>, StaticControlError> {
    if prepared.entry.record.state == super::ReservationState::Settled
        || matches!(
            prepared.entry.record.receipt.phase.as_known(),
            Some(ControlRequestPhase::Committed | ControlRequestPhase::Failed)
        )
    {
        return Ok(Some(prepared.entry.record.receipt.clone()));
    }
    Ok(None)
}

fn validate_action_shape(action: &StaticAction, method: StaticControlMethod) -> Result<(), StaticControlError> {
    let mutation = action_mutation(action)?;
    let request_id = mutation
        .request_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
        .ok_or(StaticControlError::Malformed)?;
    let parsed = trogon_decider_runtime::CommandId::from_str(request_id).map_err(|_| StaticControlError::Malformed)?;
    if parsed.as_uuid().get_version_num() != 4 || parsed.as_uuid().to_string() != request_id {
        return Err(StaticControlError::Malformed);
    }
    let issued_at = mutation.issued_at.as_option().ok_or(StaticControlError::Malformed)?;
    if issued_at.seconds <= 0 || !(0..1_000_000_000).contains(&issued_at.nanos) {
        return Err(StaticControlError::Malformed);
    }
    match (method, action) {
        (StaticControlMethod::ProvisionStaticConnection, StaticAction::Provision(intent)) => {
            if mutation.expected_revision.is_some() {
                return Err(StaticControlError::Malformed);
            }
            let parent = intent.parent.as_option().ok_or(StaticControlError::Malformed)?;
            project_id(parent)?;
            let release = intent
                .connector_release
                .as_option()
                .ok_or(StaticControlError::Malformed)?;
            if release.release_id.as_option().is_none()
                || release.definition_digest.as_option().is_none()
                || release.resource_parent.as_option().is_none()
                || intent
                    .kind
                    .as_known()
                    .is_none_or(|kind| !matches!(kind, StaticCredentialKind::ApiKey | StaticCredentialKind::Basic))
            {
                return Err(StaticControlError::Malformed);
            }
        }
        (StaticControlMethod::ReplaceStaticCredential, StaticAction::Replace(intent)) => {
            if mutation.expected_revision.is_none_or(|revision| revision == 0) {
                return Err(StaticControlError::Malformed);
            }
            let resource = intent.resource.as_option().ok_or(StaticControlError::Malformed)?;
            let parent = resource
                .resource_parent
                .as_option()
                .ok_or(StaticControlError::Malformed)?;
            project_id(parent)?;
            if resource.connection_id.as_option().is_none() {
                return Err(StaticControlError::Malformed);
            }
        }
        _ => return Err(StaticControlError::Malformed),
    }
    let encoded = match action {
        StaticAction::Provision(intent) => intent.encode_to_vec(),
        StaticAction::Replace(intent) => intent.encode_to_vec(),
    };
    if encoded.is_empty() || encoded.len() > super::MAX_INTENT_BYTES {
        return Err(StaticControlError::Malformed);
    }
    Ok(())
}

fn action_mutation(action: &StaticAction) -> Result<&ControlMutation, StaticControlError> {
    let mutation = match action {
        StaticAction::Provision(intent) => intent.mutation.as_option(),
        StaticAction::Replace(intent) => intent.mutation.as_option(),
    };
    mutation.ok_or(StaticControlError::Malformed)
}

fn action_request_id(action: &StaticAction) -> Result<&str, StaticControlError> {
    action_mutation(action)?
        .request_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
        .ok_or(StaticControlError::Malformed)
}

fn action_issued_at(action: &StaticAction) -> Result<i64, StaticControlError> {
    action_mutation(action)?
        .issued_at
        .as_option()
        .map(|issued| issued.seconds)
        .ok_or(StaticControlError::Malformed)
}

fn action_project(action: &StaticAction) -> Result<&ProjectResourceParent, StaticControlError> {
    match action {
        StaticAction::Provision(intent) => intent.parent.as_option().ok_or(StaticControlError::Malformed),
        StaticAction::Replace(intent) => intent
            .resource
            .as_option()
            .and_then(|resource| resource.resource_parent.as_option())
            .ok_or(StaticControlError::Malformed),
    }
}

fn project_id(parent: &ProjectResourceParent) -> Result<&str, StaticControlError> {
    parent
        .project_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
        .ok_or(StaticControlError::Malformed)
}

fn build_reservation(
    admitted: &AdmittedStaticRequest,
    action: &StaticAction,
    candidate: SecretRef,
    connection_id: &ConnectionId,
) -> Result<StaticCandidateReservation, StaticControlError> {
    let connection = match action {
        StaticAction::Provision(intent) => ConnectionResourceName {
            resource_parent: MessageField::some(
                intent
                    .parent
                    .as_option()
                    .cloned()
                    .ok_or(StaticControlError::Malformed)?,
            ),
            connection_id: MessageField::some(connection_id.clone()),
        },
        StaticAction::Replace(intent) => intent
            .resource
            .as_option()
            .cloned()
            .ok_or(StaticControlError::Malformed)?,
    };
    let action = match action {
        StaticAction::Provision(intent) => static_candidate_reservation::Action::Provision(Box::new(intent.clone())),
        StaticAction::Replace(intent) => static_candidate_reservation::Action::Replace(Box::new(intent.clone())),
    };
    Ok(StaticCandidateReservation {
        tenant_id: MessageField::some(admitted.tenant_id.clone()),
        operator_id: MessageField::some(admitted.operator_id.clone()),
        connection: MessageField::some(connection),
        candidate: MessageField::some(candidate),
        action: Some(action),
    })
}

fn reservation_matches(
    reservation: &StaticCandidateReservation,
    admitted: &AdmittedStaticRequest,
    action: &StaticAction,
    connection_id: &ConnectionId,
) -> bool {
    if reservation.tenant_id.as_option() != Some(&admitted.tenant_id)
        || reservation.operator_id.as_option() != Some(&admitted.operator_id)
    {
        return false;
    }
    match action {
        StaticAction::Provision(intent) => match reservation.action.as_ref() {
            Some(static_candidate_reservation::Action::Provision(stored)) => {
                stored.as_ref() == intent
                    && reservation.connection.as_option().is_some_and(|connection| {
                        connection.resource_parent.as_option() == intent.parent.as_option()
                            && connection.connection_id.as_option() == Some(connection_id)
                    })
            }
            _ => false,
        },
        StaticAction::Replace(intent) => match reservation.action.as_ref() {
            Some(static_candidate_reservation::Action::Replace(stored)) => {
                stored.as_ref() == intent && reservation.connection.as_option() == intent.resource.as_option()
            }
            _ => false,
        },
    }
}

fn reservation_connection(
    reservation: &StaticCandidateReservation,
) -> Result<ConnectionResourceName, StaticControlError> {
    reservation
        .connection
        .as_option()
        .cloned()
        .ok_or(StaticControlError::Internal)
}

fn receipt(
    request_id: &str,
    action: &StaticAction,
    phase: ControlRequestPhase,
    connection: &ConnectionResourceName,
    parent: &ProjectResourceParent,
    accepted_at_seconds: i64,
    failure: Option<ControlFailureReason>,
) -> Result<ControlRequestRecord, StaticControlError> {
    if accepted_at_seconds <= 0 {
        return Err(StaticControlError::Internal);
    }
    Ok(ControlRequestRecord {
        request_id: MessageField::some(ControlRequestId {
            value: request_id.to_owned(),
        }),
        action: match action {
            StaticAction::Provision(_) => ControlAction::ProvisionStaticConnection.into(),
            StaticAction::Replace(_) => ControlAction::ReplaceStaticCredential.into(),
        },
        phase: phase.into(),
        connection: MessageField::some(connection.clone()),
        authorization_attempt: MessageField::none(),
        accepted_at: MessageField::some(Timestamp {
            seconds: accepted_at_seconds,
            nanos: 0,
            ..Default::default()
        }),
        failure: match failure {
            Some(reason) => MessageField::some(ControlFailure {
                reason: reason.into(),
                retry_after: MessageField::none(),
            }),
            None => MessageField::none(),
        },
        resource_parent: MessageField::some(parent.clone()),
    })
}

fn connection_ref(
    resource: &ConnectionResourceName,
    configuration: &CommittedConfiguration,
    release: &ConnectorReleaseRef,
) -> Result<ConnectionRef, StaticControlError> {
    Ok(ConnectionRef {
        connection_id: resource.connection_id.clone(),
        configuration_digest: configuration.configuration_digest.clone(),
        connector_release_ref: MessageField::some(release.clone()),
        resource_parent: resource.resource_parent.clone(),
    })
}

pub(super) fn static_configuration(
    release: &ConnectorReleaseRef,
    actor_subject_kind: ProviderSubjectKind,
    kind: StaticCredentialKind,
) -> Result<CommittedConfiguration, StaticControlError> {
    let method = match kind {
        StaticCredentialKind::ApiKey => authentication::Method::ApiCredential(Box::new(ApiCredentialAuthentication {})),
        StaticCredentialKind::Basic => authentication::Method::Basic(Box::new(BasicAuthentication {})),
        _ => return Err(StaticControlError::Malformed),
    };
    let configuration = ConnectionConfiguration {
        contract_version: "1".to_owned(),
        connector_release_ref: MessageField::some(release.clone()),
        provider_app_ref: MessageField::none(),
        actor_subject_kind: actor_subject_kind.into(),
        requested_scopes: Vec::new(),
        authentication: MessageField::some(Authentication { method: Some(method) }),
    };
    let bytes = configuration.encode_to_vec();
    let digest = Digest {
        algorithm: "sha256".to_owned(),
        value: Sha256::digest(&bytes).to_vec(),
    };
    Ok(CommittedConfiguration {
        configuration: MessageField::some(configuration),
        configuration_digest: MessageField::some(digest),
        configuration_bytes: bytes,
    })
}

fn provisioning_ref(
    key: &StaticReservationKey,
    connection: &ConnectionRef,
    authorization_generation: u64,
    owner: ConnectionOwner,
) -> ProvisioningRef {
    ProvisioningRef {
        operation_id: MessageField::some(CredentialOperationId {
            value: key.operation_id(),
        }),
        connection: MessageField::some(connection.clone()),
        authorization_generation,
        owner: MessageField::some(owner),
    }
}

fn store_correlation(action: &StaticAction) -> Result<AuditCorrelationId, StaticControlError> {
    AuditCorrelationId::new(action_request_id(action)?).map_err(|_| StaticControlError::Internal)
}

fn unique_binding<'a>(bindings: &'a [CredentialBinding], role: &CredentialRoleName) -> Option<&'a CredentialBinding> {
    let mut matches = bindings.iter().filter(|binding| binding.role.as_option() == Some(role));
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first)
}

fn binding_matches(bindings: &[CredentialBinding], role: &CredentialRoleName, candidate: &SecretRef) -> bool {
    unique_binding(bindings, role).is_some_and(|binding| binding.secret_ref.as_option() == Some(candidate))
}

mod constants;
use constants::ISSUANCE_WINDOW_FUTURE_SECONDS;
use constants::ISSUANCE_WINDOW_PAST_SECONDS;
use constants::RESERVATION_LEASE_SECONDS;
