use trogon_credential_aggregate::proto::revoked_to_proto;
use trogon_credential_domain::{CredentialKey, CredentialRef};
use trogon_decider_runtime::{Active, CommandSnapshotPolicy, Decider, Decision, FrequencySnapshot, WritePrecondition};
use trogonai_proto::gateway::credentials::v1;

use super::state::{CredentialDecideError, CredentialPhase, ensure_recorded_ref};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevokeCredential {
    stream_id: CredentialKey,
    credential_ref: CredentialRef,
}

impl RevokeCredential {
    pub fn new(credential_ref: CredentialRef) -> Self {
        Self {
            stream_id: credential_ref.key(),
            credential_ref,
        }
    }

    pub(crate) fn ensure_revocable(&self, state: &super::state::CredentialState) -> Result<(), CredentialDecideError> {
        let current = state.phase();
        let current_ref = match current {
            CredentialPhase::Active(current_ref) | CredentialPhase::RotationPending(current_ref) => current_ref,
            _ => {
                return Err(CredentialDecideError::CredentialNotActive {
                    credential_id: self.credential_ref.id().clone(),
                });
            }
        };
        ensure_recorded_ref(current_ref, &self.credential_ref)
    }
}

impl Decider for RevokeCredential {
    type StreamId = CredentialKey;
    type State = super::state::CredentialState;
    type Event = v1::CredentialEvent;
    type DecideError = CredentialDecideError;

    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &Self::StreamId {
        &self.stream_id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        command.ensure_revocable(state.into_state())?;
        Ok(Decision::event(v1::CredentialEvent {
            event: Some(revoked_to_proto(&command.credential_ref).into()),
        }))
    }
}

impl CommandSnapshotPolicy for RevokeCredential {
    type SnapshotPolicy = FrequencySnapshot;

    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::CREDENTIAL_SNAPSHOT_POLICY;
}
