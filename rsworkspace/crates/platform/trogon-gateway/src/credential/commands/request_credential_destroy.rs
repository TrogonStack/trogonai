use trogon_credential_aggregate::proto::destroy_requested_to_proto;
use trogon_credential_domain::{CredentialDestroyReason, CredentialKey, CredentialRef};
use trogon_decider_runtime::{Active, CommandSnapshotPolicy, Decider, Decision, FrequencySnapshot, WritePrecondition};
use trogonai_proto::gateway::credentials::v1;

use super::state::{CredentialDecideError, CredentialPhase, ensure_recorded_ref};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestCredentialDestroy {
    stream_id: CredentialKey,
    credential_ref: CredentialRef,
    reason: CredentialDestroyReason,
}

impl RequestCredentialDestroy {
    pub fn new(credential_ref: CredentialRef, reason: CredentialDestroyReason) -> Self {
        Self {
            stream_id: credential_ref.key(),
            credential_ref,
            reason,
        }
    }

    pub fn credential_ref(&self) -> &CredentialRef {
        &self.credential_ref
    }
}

impl Decider for RequestCredentialDestroy {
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
        match current {
            CredentialPhase::Revoked(current_ref) | CredentialPhase::CleanupFailed(current_ref) => {
                ensure_recorded_ref(current_ref, &command.credential_ref)?;
            }
            CredentialPhase::Destroyed(current_ref) => {
                ensure_recorded_ref(current_ref, &command.credential_ref)?;
                return Err(CredentialDecideError::CredentialAlreadyDestroyed {
                    credential_id: command.credential_ref.id().clone(),
                });
            }
            CredentialPhase::DestroyRequested(_) => {
                return Err(CredentialDecideError::CredentialDestroyAlreadyRequested {
                    credential_id: command.credential_ref.id().clone(),
                });
            }
            _ => {
                return Err(CredentialDecideError::CredentialNotRevokedOrExpired {
                    credential_id: command.credential_ref.id().clone(),
                });
            }
        }

        Ok(Decision::event(v1::CredentialEvent {
            event: Some(destroy_requested_to_proto(&command.credential_ref, &command.reason).into()),
        }))
    }
}

impl CommandSnapshotPolicy for RequestCredentialDestroy {
    type SnapshotPolicy = FrequencySnapshot;

    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::CREDENTIAL_SNAPSHOT_POLICY;
}
