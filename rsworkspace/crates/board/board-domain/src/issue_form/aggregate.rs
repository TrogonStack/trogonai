//! Issue form aggregate: one event stream per board form.
use super::IssueForm;
use super::proto::{channel_from_proto, channel_to_proto};
use crate::{board::ChannelPath, issue::IssueError};
use buffa::MessageField;
use std::collections::BTreeMap;
use std::convert::Infallible;
use trogon_decider::{Active, Decider, Decision, Evolve, StateSnapshot, Terminal, TerminalCheck, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_board_coordination_proto::forms::{IssueFormEventCase, IssueFormStateSnapshotPayloadError, state_v1, v1};

/// Current form state rebuilt from one form's event stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IssueFormState {
    revision: u64,
    channel: Option<ChannelPath>,
    form: Option<IssueForm>,
    archived: BTreeMap<u64, IssueForm>,
}

impl IssueFormState {
    /// Revision of the latest save or delete. Zero means the form never existed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Channel the form is bound to. It stays bound after a delete.
    pub fn channel(&self) -> Option<&ChannelPath> {
        self.channel.as_ref()
    }

    /// The live form, absent before creation and after deletion.
    pub fn form(&self) -> Option<&IssueForm> {
        self.form.as_ref()
    }

    /// The form as it was at `revision`, from the live head or the archive.
    pub fn form_at(&self, revision: u64) -> Option<&IssueForm> {
        self.form
            .as_ref()
            .filter(|form| form.revision == revision)
            .or_else(|| self.archived.get(&revision))
    }

    fn archive_current(&mut self) {
        if let Some(form) = self.form.take() {
            self.archived.insert(form.revision, form);
        }
    }

    fn next_revision(&self, expected: u64) -> Result<u64, IssueError> {
        if expected != self.revision {
            return Err(IssueError::RevisionConflict);
        }
        expected
            .checked_add(1)
            .ok_or(IssueError::Invalid("form revision overflow"))
    }
}

impl Evolve<v1::IssueFormEvent> for IssueFormState {
    type Error = IssueError;

    fn evolve(self, event: &v1::IssueFormEvent) -> Result<Self, Self::Error> {
        let mut state = self;
        match event.event.as_ref().ok_or(IssueError::Invalid("issue form event"))? {
            IssueFormEventCase::Saved(saved) => {
                let form = IssueForm::try_from(saved.form.as_option().ok_or(IssueError::Invalid("saved form"))?)?;
                if Some(form.revision) != state.revision.checked_add(1) {
                    return Err(IssueError::Invalid("saved form revision"));
                }
                state.archive_current();
                state.revision = form.revision;
                state.channel = Some(form.channel.clone());
                state.form = Some(form);
            }
            IssueFormEventCase::Deleted(deleted) => {
                if state.form.is_none() || Some(deleted.revision) != state.revision.checked_add(1) {
                    return Err(IssueError::Invalid("deleted form revision"));
                }
                state.archive_current();
                state.revision = deleted.revision;
            }
        }
        Ok(state)
    }
}

impl Terminal for IssueFormState {
    type Outcome = Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}

/// Creates or edits a form. `expected` is the revision the caller last read.
#[derive(Clone, Debug)]
pub struct SaveIssueForm {
    expected: u64,
    form: IssueForm,
}

impl SaveIssueForm {
    pub fn new(expected: u64, form: IssueForm) -> Result<Self, IssueError> {
        form.validate()?;
        Ok(Self { expected, form })
    }

    pub fn form(&self) -> &IssueForm {
        &self.form
    }
}

impl Decider for SaveIssueForm {
    type StreamId = str;
    type State = IssueFormState;
    type Event = v1::IssueFormEvent;
    type DecideError = IssueError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.form.id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let revision = state.next_revision(command.expected)?;
        if state
            .channel
            .as_ref()
            .is_some_and(|channel| channel != &command.form.channel)
        {
            return Err(IssueError::Invalid("form channel is immutable"));
        }
        let mut form = command.form.clone();
        form.revision = revision;
        Ok(Decision::event(event(IssueFormEventCase::Saved(Box::new(
            v1::IssueFormSaved {
                form: MessageField::some(v1::IssueForm::from(&form)),
            },
        )))))
    }
}

/// Deletes the live form. The channel binding and revision history remain.
#[derive(Clone, Debug)]
pub struct DeleteIssueForm {
    pub id: String,
    pub expected: u64,
}

impl Decider for DeleteIssueForm {
    type StreamId = str;
    type State = IssueFormState;
    type Event = v1::IssueFormEvent;
    type DecideError = IssueError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.id
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let revision = state.next_revision(command.expected)?;
        if state.form.is_none() {
            return Err(IssueError::Missing);
        }
        Ok(Decision::event(event(IssueFormEventCase::Deleted(Box::new(
            v1::IssueFormDeleted { revision },
        )))))
    }
}

fn event(case: IssueFormEventCase) -> v1::IssueFormEvent {
    v1::IssueFormEvent { event: Some(case) }
}

fn state_to_proto(state: &IssueFormState) -> state_v1::IssueFormStateSnapshot {
    state_v1::IssueFormStateSnapshot {
        revision: state.revision,
        channel: state.channel.as_ref().map(channel_to_proto).into(),
        form: state.form.as_ref().map(v1::IssueForm::from).into(),
        archived: state.archived.values().map(v1::IssueForm::from).collect(),
    }
}

fn state_from_proto(snapshot: &state_v1::IssueFormStateSnapshot) -> Result<IssueFormState, IssueError> {
    Ok(IssueFormState {
        revision: snapshot.revision,
        channel: snapshot
            .channel
            .as_option()
            .map(|channel| channel_from_proto(Some(channel)))
            .transpose()?,
        form: snapshot.form.as_option().map(IssueForm::try_from).transpose()?,
        archived: snapshot
            .archived
            .iter()
            .map(|form| IssueForm::try_from(form).map(|form| (form.revision, form)))
            .collect::<Result<_, _>>()?,
    })
}

impl StateSnapshot for IssueFormState {
    type Payload = Self;
}

impl AsRef<Self> for IssueFormState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for IssueFormState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::IssueFormStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for IssueFormState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        <state_v1::IssueFormStateSnapshot as SnapshotPayloadEncode>::encode(&state_to_proto(self))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum IssueFormSnapshotDecodeError {
    #[error(transparent)]
    Protobuf(#[from] IssueFormStateSnapshotPayloadError),
    #[error(transparent)]
    Form(#[from] IssueError),
}

impl SnapshotPayloadDecode for IssueFormState {
    type Error = IssueFormSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::IssueFormStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        Ok(state_from_proto(&snapshot)?)
    }
}

#[cfg(test)]
mod tests;
