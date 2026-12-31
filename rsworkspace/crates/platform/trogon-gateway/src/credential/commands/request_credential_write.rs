use trogon_credential_aggregate::proto::write_requested_to_proto;
use trogon_credential_domain::{CredentialIdentity, CredentialKey};
use trogon_decider_runtime::{Active, CommandSnapshotPolicy, Decider, Decision, FrequencySnapshot, WritePrecondition};
use trogonai_proto::gateway::credentials::v1;

use super::state::{CredentialDecideError, CredentialPhase, ensure_recorded_identity};

/// Opens a credential's stream, or reopens it after a failed write or a destroy.
///
/// A stream records its identity once, so a reopening write must carry that same
/// identity.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RequestCredentialWrite {
    stream_id: CredentialKey,
    identity: CredentialIdentity,
}

impl RequestCredentialWrite {
    pub fn new(identity: CredentialIdentity) -> Self {
        Self {
            stream_id: identity.key(),
            identity,
        }
    }

    pub fn stream_id(&self) -> &CredentialKey {
        &self.stream_id
    }

    pub fn identity(&self) -> &CredentialIdentity {
        &self.identity
    }
}

impl Decider for RequestCredentialWrite {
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
            CredentialPhase::Missing => {}
            CredentialPhase::WriteFailed(failed) => {
                ensure_recorded_identity(failed, &command.identity)?;
            }
            CredentialPhase::Destroyed(destroyed) => {
                ensure_recorded_identity(destroyed.identity(), &command.identity)?;
            }
            CredentialPhase::Revoked(_) => {
                return Err(CredentialDecideError::Revoked {
                    credential_id: command.identity.id().clone(),
                });
            }
            _ => {
                return Err(CredentialDecideError::AlreadyExists {
                    credential_id: command.identity.id().clone(),
                });
            }
        }

        Ok(Decision::event(v1::CredentialEvent {
            event: Some(write_requested_to_proto(&command.identity).into()),
        }))
    }
}

impl CommandSnapshotPolicy for RequestCredentialWrite {
    type SnapshotPolicy = FrequencySnapshot;

    const SNAPSHOT_POLICY: Self::SnapshotPolicy = super::snapshot::CREDENTIAL_SNAPSHOT_POLICY;
}
