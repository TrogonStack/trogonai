use trogon_credential_aggregate::proto::destroy_failed_to_proto;
use trogon_credential_domain::{CredentialFailureReason, CredentialKey, CredentialRef};
use trogon_decider_runtime::{Active, CommandSnapshotPolicy, Decider, Decision, FrequencySnapshot, WritePrecondition};
use trogonai_proto::gateway::credentials::v1;

use super::state::{CredentialDecideError, CredentialPhase, ensure_recorded_ref};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecordCredentialDestroyFailure {
    stream_id: CredentialKey,
    credential_ref: CredentialRef,
    reason: CredentialFailureReason,
}

impl RecordCredentialDestroyFailure {
    pub fn new(credential_ref: CredentialRef, reason: CredentialFailureReason) -> Self {
        Self {
            stream_id: credential_ref.key(),
            credential_ref,
            reason,
        }
    }
}

impl Decider for RecordCredentialDestroyFailure {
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
        let CredentialPhase::DestroyRequested(current_ref) = current else {
            return Err(CredentialDecideError::CredentialDestroyNotPending {
                credential_id: command.credential_ref.id().clone(),
            });
        };
        ensure_recorded_ref(current_ref, &command.credential_ref)?;
        Ok(Decision::event(v1::CredentialEvent {
            event: Some(destroy_failed_to_proto(&command.credential_ref, &command.reason).into()),
        }))
    }
}

impl CommandSnapshotPolicy for RecordCredentialDestroyFailure {
    type SnapshotPolicy = FrequencySnapshot;

    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::CREDENTIAL_SNAPSHOT_POLICY;
}
