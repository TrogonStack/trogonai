use trogon_credential_aggregate::proto::rotated_to_proto;
use trogon_credential_domain::{CredentialKey, CredentialMetadata};
use trogon_decider_runtime::{Active, CommandSnapshotPolicy, Decider, Decision, FrequencySnapshot, WritePrecondition};
use trogonai_proto::gateway::credentials::v1;

use super::state::{CredentialDecideError, CredentialPhase, ensure_active_metadata, ensure_recorded_identity};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivateCredentialRotation {
    stream_id: CredentialKey,
    metadata: CredentialMetadata,
}

impl ActivateCredentialRotation {
    pub fn new(metadata: CredentialMetadata) -> Self {
        Self {
            stream_id: metadata.reference().key(),
            metadata,
        }
    }
}

impl Decider for ActivateCredentialRotation {
    type StreamId = CredentialKey;
    type State = super::state::CredentialState;
    type Event = v1::CredentialEvent;
    type DecideError = CredentialDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = state.phase();
        let CredentialPhase::RotationPending(current_ref) = current else {
            return Err(CredentialDecideError::CredentialRotationNotPending {
                credential_id: command.metadata.reference().id().clone(),
            });
        };

        ensure_active_metadata(&command.metadata)?;
        ensure_recorded_identity(current_ref.identity(), command.metadata.reference().identity())?;
        if command.metadata.reference().version() <= current_ref.version() {
            return Err(CredentialDecideError::RotationVersionNotNewer);
        }

        Ok(Decision::event(v1::CredentialEvent {
            event: Some(rotated_to_proto(current_ref, &command.metadata).into()),
        }))
    }
}

impl CommandSnapshotPolicy for ActivateCredentialRotation {
    type SnapshotPolicy = FrequencySnapshot;

    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::CREDENTIAL_SNAPSHOT_POLICY;
}
