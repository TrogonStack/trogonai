use super::{AccessContext, Board, BoardEvent, ChannelPath, Permission, board_event, v1};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};
pub use v1::source_transfer_admission_recorded::Outcome;

pub struct AdmitSourceTransfer<'a> {
    pub board: &'a str,
    pub id: &'a str,
    pub digest: [u8; 32],
    pub caller: &'a AccessContext,
    pub channel: &'a ChannelPath,
    pub is_author: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum AdmissionError {
    #[error("source admission already recorded")]
    Recorded(Outcome),
    #[error("transfer input differs from the recorded admission")]
    Conflict,
    #[error("invalid queued authorization change")]
    InvalidPendingChange,
}

impl Board {
    pub fn source_admission(&self, id: &str) -> Option<&v1::SourceTransferAdmissionRecorded> {
        self.view.source_admissions.get(id)
    }
}

impl Decider for AdmitSourceTransfer<'_> {
    type StreamId = str;
    type State = Board;
    type Event = BoardEvent;
    type DecideError = AdmissionError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.board
    }

    fn decide(state: Active<'_, Board>, cmd: &Self) -> Result<Decision<Self>, AdmissionError> {
        let state = state.into_state();
        if let Some(prior) = state.source_admission(cmd.id) {
            return Err(if prior.input_digest.as_slice() == cmd.digest {
                AdmissionError::Recorded(prior.outcome)
            } else {
                AdmissionError::Conflict
            });
        }
        let mut permissions = state.resolve(cmd.caller, cmd.channel).permissions;
        if !state.view.pending_changes.is_empty() {
            let mut projected = state.clone();
            for pending in state.view.pending_changes.values() {
                for event in &pending.changes {
                    projected
                        .apply(event)
                        .map_err(|_| AdmissionError::InvalidPendingChange)?;
                }
                if projected.references_unknown_group(state, cmd.caller, cmd.channel) {
                    permissions.clear();
                    break;
                }
                let next = projected.resolve(cmd.caller, cmd.channel);
                permissions.retain(|permission| next.permissions.contains(permission));
            }
        }
        let outcome = if !permissions.contains(&Permission::Read) {
            Outcome::Unreadable
        } else if permissions.contains(&Permission::Manage) {
            Outcome::AllowedAsManager
        } else if cmd.is_author && permissions.contains(&Permission::Post) {
            Outcome::Allowed
        } else {
            Outcome::Denied
        };
        Ok(Decision::event(board_event(v1::SourceTransferAdmissionRecorded {
            transfer_id: cmd.id.into(),
            input_digest: cmd.digest.into(),
            outcome,
        })))
    }
}
