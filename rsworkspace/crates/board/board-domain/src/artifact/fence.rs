use super::{ArtifactError, ArtifactEvent, ArtifactOutcome, Artifacts, v1};
use trogon_decider::{Active, Decider, Decision, WritePrecondition};

pub struct ChangeTransferFence<'a> {
    stream: String,
    transfer: &'a str,
    issue: &'a str,
    actor: &'a str,
    release: bool,
}

impl<'a> ChangeTransferFence<'a> {
    pub fn new(issue: &'a str, transfer: &'a str, actor: &'a str, release: bool) -> Self {
        Self {
            stream: super::stream_id(issue),
            issue,
            transfer,
            actor,
            release,
        }
    }
}

impl Decider for ChangeTransferFence<'_> {
    type StreamId = str;
    type State = Artifacts;
    type Event = ArtifactEvent;
    type DecideError = ArtifactError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream
    }

    fn decide(state: Active<Artifacts>, cmd: &Self) -> Result<Decision<Self>, ArtifactError> {
        let closed = state.released_transfers.iter().any(|id| id == cmd.transfer);
        let held = state.transfer_fence.as_deref();
        if cmd.release && closed || !cmd.release && held == Some(cmd.transfer) {
            return Err(ArtifactError::AlreadyFenced);
        }
        if closed || held.is_some_and(|id| id != cmd.transfer) {
            return Err(ArtifactError::TransferFenceConflict);
        }
        let outcome = if cmd.release {
            v1::ArtifactTransferReleased {
                transfer_id: cmd.transfer.into(),
            }
            .into()
        } else {
            v1::ArtifactTransferFenced {
                transfer_id: cmd.transfer.into(),
            }
            .into()
        };
        Ok(Decision::event(ArtifactEvent {
            actor: cmd.actor.into(),
            issue_id: cmd.issue.into(),
            outcome: ArtifactOutcome { outcome: Some(outcome) }.into(),
            ..Default::default()
        }))
    }
}
