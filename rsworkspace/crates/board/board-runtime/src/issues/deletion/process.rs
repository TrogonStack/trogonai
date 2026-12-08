//! Deletion process manager state, one stream per deleted issue.
//!
//! The issue ledger's `issue.deleted` event starts the process. Each step is
//! recorded on `{board}.issue_deleted.{id}` after the command it stands for
//! succeeded, so a crash resumes at the first step without a record. Stores
//! written before the process manager hold a single `issue.deleted` event on
//! that subject, which replays as a completed process. That marker is either a
//! bare `DeletedIssue` protobuf or, when written before the protobuf
//! migration, the legacy JSON tombstone.

use std::convert::Infallible;

use buffa::Message as _;
use trogon_decider::{
    Decider, Decision, EventData, EventDecode, EventDecodeOutcome, EventEncode, EventType, Evolve, WritePrecondition,
};
use trogon_decider_runtime::EventIdentity;
use trogonai_proto::issues::v1;

use super::constants::{ARTIFACTS_FENCED_TYPE, COMPLETED_TYPE, STARTED_TYPE, THREAD_FENCED_TYPE};

/// Progress of one issue deletion, in the order the steps run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum DeletionStep {
    Started,
    ThreadFenced,
    ArtifactsFenced,
    Completed,
}

impl DeletionStep {
    const fn previous(self) -> Option<Self> {
        match self {
            Self::Started => None,
            Self::ThreadFenced => Some(Self::Started),
            Self::ArtifactsFenced => Some(Self::ThreadFenced),
            Self::Completed => Some(Self::ArtifactsFenced),
        }
    }

    const fn event_type(self) -> &'static str {
        match self {
            Self::Started => STARTED_TYPE,
            Self::ThreadFenced => THREAD_FENCED_TYPE,
            Self::ArtifactsFenced => ARTIFACTS_FENCED_TYPE,
            Self::Completed => COMPLETED_TYPE,
        }
    }

    fn from_event_type(kind: &str) -> Option<Self> {
        [
            Self::Started,
            Self::ThreadFenced,
            Self::ArtifactsFenced,
            Self::Completed,
        ]
        .into_iter()
        .find(|step| step.event_type() == kind)
    }
}

/// Records one deletion step on the process manager stream.
pub(super) struct RecordDeletionStep {
    pub(super) stream_id: String,
    pub(super) step: DeletionStep,
    pub(super) record: v1::DeletedIssue,
}

#[derive(Clone, Debug)]
pub(super) struct DeletionStepRecorded {
    step: DeletionStep,
    record: v1::DeletedIssue,
}

/// Last step the process manager recorded.
#[derive(Default)]
pub(super) struct DeletionProcess {
    reached: Option<DeletionStep>,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum DeletionProcessError {
    #[error("deletion step already recorded")]
    AlreadyRecorded,
    #[error("deletion step {0:?} cannot run before its previous step")]
    OutOfOrder(DeletionStep),
}

impl Evolve<DeletionStepRecorded> for DeletionProcess {
    type Error = Infallible;

    fn evolve(self, event: &DeletionStepRecorded) -> Result<Self, Self::Error> {
        Ok(Self {
            reached: self.reached.max(Some(event.step)),
        })
    }
}

impl Decider for RecordDeletionStep {
    type StreamId = str;
    type State = DeletionProcess;
    type Event = DeletionStepRecorded;
    type DecideError = DeletionProcessError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.stream_id
    }

    fn decide(state: &DeletionProcess, command: &Self) -> Result<Decision<Self>, DeletionProcessError> {
        if state.reached >= Some(command.step) {
            return Err(DeletionProcessError::AlreadyRecorded);
        }
        if state.reached != command.step.previous() {
            return Err(DeletionProcessError::OutOfOrder(command.step));
        }
        Ok(Decision::event(DeletionStepRecorded {
            step: command.step,
            record: command.record.clone(),
        }))
    }
}

impl EventType for DeletionStepRecorded {
    type Error = Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(self.step.event_type())
    }
}

impl EventEncode for DeletionStepRecorded {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.record.encode_to_vec())
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum DeletionStepDecodeError {
    #[error(transparent)]
    Proto(#[from] buffa::DecodeError),
    #[error(transparent)]
    LegacyJson(#[from] serde_json::Error),
}

impl EventDecode for DeletionStepRecorded {
    type Error = DeletionStepDecodeError;

    fn decode(event: EventData<'_>) -> Result<EventDecodeOutcome<Self>, Self::Error> {
        let Some(step) = DeletionStep::from_event_type(event.event_type) else {
            return Ok(EventDecodeOutcome::Skipped);
        };
        // A protobuf `DeletedIssue` never starts with `{` (field 15, start group),
        // so the leading byte tells a pre-migration JSON marker apart.
        let record = if event.payload.first() == Some(&b'{') {
            trogonai_proto::issues::decode_legacy_tombstone(event.payload)?
        } else {
            v1::DeletedIssue::decode_from_slice(event.payload)?
        };
        Ok(EventDecodeOutcome::Decoded(Self { step, record }))
    }
}

impl EventIdentity for DeletionStepRecorded {}

#[cfg(test)]
mod tests;
