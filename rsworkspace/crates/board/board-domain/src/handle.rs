//! Handle reservation aggregate: one event stream per handle.
//!
//! A handle is held by at most one owner at a time. The stream's expected version
//! serializes racing reservations, so exactly one owner wins a contested handle.
use crate::board::{BoardStateError, owner_to_proto};
use crate::watcher::Owner;
use buffa::MessageField;
use std::convert::Infallible;
use trogon_decider::{Decider, Decision, Evolve, StateSnapshot, WritePrecondition};
use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};
use trogonai_proto::board::handles::{HandleEventCase, HandleStateSnapshotPayloadError, state_v1, v1};

/// The board and principal a handle is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandleOwner {
    pub board: String,
    pub owner: Owner,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HandleError {
    /// The same owner already holds the handle. Callers treat this as a successful no-op.
    #[error("handle is already held by this owner")]
    AlreadyHeld,
    #[error("handle is reserved by a different owner")]
    AlreadyReserved,
    #[error("handle is not reserved")]
    NotReserved,
    #[error("handle is held by a different owner")]
    NotOwner,
    /// The stream already has history, so a legacy record is never imported over it.
    #[error("handle history already exists")]
    AlreadyImported,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

impl From<BoardStateError> for HandleError {
    fn from(_: BoardStateError) -> Self {
        Self::Invalid("handle owner")
    }
}

/// Current holder rebuilt from one handle's event stream.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HandleState {
    holder: Option<HandleOwner>,
    initialized: bool,
}

impl HandleState {
    pub fn holder(&self) -> Option<&HandleOwner> {
        self.holder.as_ref()
    }

    /// True once the handle stream recorded any event.
    pub fn initialized(&self) -> bool {
        self.initialized
    }
}

impl Evolve<v1::HandleEvent> for HandleState {
    type Error = HandleError;

    fn evolve(mut self, event: &v1::HandleEvent) -> Result<Self, Self::Error> {
        self.initialized = true;
        match event.event.as_ref().ok_or(HandleError::Invalid("handle event"))? {
            HandleEventCase::Reserved(reserved) => {
                if self.holder.is_some() {
                    return Err(HandleError::AlreadyReserved);
                }
                self.holder = Some(owner_from_proto(reserved.owner.as_option())?);
            }
            HandleEventCase::Released(released) => {
                let owner = owner_from_proto(released.owner.as_option())?;
                if self.holder.as_ref() != Some(&owner) {
                    return Err(HandleError::NotOwner);
                }
                self.holder = None;
            }
        }
        Ok(self)
    }
}

/// Reserves `handle` for `holder`. `imported` marks a reservation copied from a legacy record.
#[derive(Clone, Debug)]
pub struct ReserveHandle {
    pub handle: String,
    pub holder: HandleOwner,
    pub imported: bool,
}

impl Decider for ReserveHandle {
    type StreamId = str;
    type State = HandleState;
    type Event = v1::HandleEvent;
    type DecideError = HandleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.handle
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        if command.imported && state.initialized {
            return Err(HandleError::AlreadyImported);
        }
        match &state.holder {
            Some(holder) if holder == &command.holder => Err(HandleError::AlreadyHeld),
            Some(_) => Err(HandleError::AlreadyReserved),
            None => Ok(Decision::event(v1::HandleEvent {
                event: Some(HandleEventCase::Reserved(Box::new(v1::HandleReserved {
                    owner: MessageField::some(owner_to_handle_proto(&command.holder)),
                    imported: command.imported,
                }))),
            })),
        }
    }
}

/// Releases `handle`. Only the current holder may release it.
#[derive(Clone, Debug)]
pub struct ReleaseHandle {
    pub handle: String,
    pub holder: HandleOwner,
}

impl Decider for ReleaseHandle {
    type StreamId = str;
    type State = HandleState;
    type Event = v1::HandleEvent;
    type DecideError = HandleError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.handle
    }

    fn decide(state: &Self::State, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        match &state.holder {
            None => Err(HandleError::NotReserved),
            Some(holder) if holder != &command.holder => Err(HandleError::NotOwner),
            Some(_) => Ok(Decision::event(v1::HandleEvent {
                event: Some(HandleEventCase::Released(Box::new(v1::HandleReleased {
                    owner: MessageField::some(owner_to_handle_proto(&command.holder)),
                }))),
            })),
        }
    }
}

fn owner_to_handle_proto(holder: &HandleOwner) -> v1::HandleOwner {
    v1::HandleOwner {
        board: holder.board.clone(),
        owner: MessageField::some(owner_to_proto(&holder.owner)),
    }
}

fn owner_from_proto(holder: Option<&v1::HandleOwner>) -> Result<HandleOwner, HandleError> {
    let holder = holder.ok_or(HandleError::Invalid("handle owner"))?;
    Ok(HandleOwner {
        board: holder.board.clone(),
        owner: Owner::try_from(holder.owner.as_option().ok_or(HandleError::Invalid("handle owner"))?)?,
    })
}

impl StateSnapshot for HandleState {
    type Payload = Self;
}

impl AsRef<Self> for HandleState {
    fn as_ref(&self) -> &Self {
        self
    }
}

impl SnapshotType for HandleState {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::HandleStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for HandleState {
    type Error = Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        <state_v1::HandleStateSnapshot as SnapshotPayloadEncode>::encode(&state_v1::HandleStateSnapshot {
            owner: self.holder.as_ref().map(owner_to_handle_proto).into(),
            initialized: self.initialized,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HandleSnapshotDecodeError {
    #[error(transparent)]
    Protobuf(#[from] HandleStateSnapshotPayloadError),
    #[error(transparent)]
    Handle(#[from] HandleError),
}

impl SnapshotPayloadDecode for HandleState {
    type Error = HandleSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let snapshot = <state_v1::HandleStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        Ok(Self {
            holder: snapshot
                .owner
                .as_option()
                .map(|owner| owner_from_proto(Some(owner)))
                .transpose()?,
            initialized: snapshot.initialized,
        })
    }
}

#[cfg(test)]
mod tests;
