use trogon_credential_aggregate::proto::{active_credential_ref, decode_message_field, rotated_to_proto};
use trogon_credential_domain::{CredentialKey, CredentialMetadata};
use trogon_decider_runtime::{Active, CommandSnapshotPolicy, Decider, Decision, FrequencySnapshot, WritePrecondition};
use trogonai_proto::gateway::credentials::{CredentialStateSnapshotCase, v1};

use super::state::{CredentialDecideError, ensure_active_metadata, ensure_recorded_identity};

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

    fn decide(state: Active<'_, Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let current = state.state.as_ref().ok_or(CredentialDecideError::MissingState)?;
        let CredentialStateSnapshotCase::RotationPending(rotation) = current else {
            return Err(CredentialDecideError::CredentialRotationNotPending {
                credential_id: command.metadata.reference().id().clone(),
            });
        };
        let active = decode_message_field("rotation_pending.active", &rotation.active)?;
        let previous_credential_ref = active_credential_ref(active)?;

        ensure_active_metadata(&command.metadata)?;
        ensure_recorded_identity(
            previous_credential_ref.identity(),
            command.metadata.reference().identity(),
        )?;
        if command.metadata.reference().version() <= previous_credential_ref.version() {
            return Err(CredentialDecideError::RotationVersionNotNewer);
        }

        Ok(Decision::event(v1::CredentialEvent {
            event: Some(rotated_to_proto(&previous_credential_ref, &command.metadata).into()),
        }))
    }
}

impl CommandSnapshotPolicy for ActivateCredentialRotation {
    type SnapshotPolicy = FrequencySnapshot;

    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::CREDENTIAL_SNAPSHOT_POLICY;
}
