use super::{AccessContext, Board, BoardEvent, BoardStateError, ChannelPath, board_event, v1};
use trogon_decider::{Active, Decider, Decision, Events, WritePrecondition};

#[derive(Debug, Clone, PartialEq)]
pub(super) struct HeldPermit {
    pub(super) raw: v1::TransferPermit,
    pub(super) caller: AccessContext,
    pub(super) channel: ChannelPath,
}

impl TryFrom<&v1::TransferPermit> for HeldPermit {
    type Error = BoardStateError;

    fn try_from(permit: &v1::TransferPermit) -> Result<Self, Self::Error> {
        Ok(Self {
            caller: permit
                .caller
                .as_option()
                .ok_or(BoardStateError::MissingField("permit caller"))?
                .try_into()?,
            channel: permit
                .channel
                .as_option()
                .ok_or(BoardStateError::MissingField("permit channel"))?
                .try_into()?,
            raw: permit.clone(),
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PermitError {
    #[error("transfer permit already held")]
    AlreadyHeld,
    #[error("transfer permit already released")]
    AlreadyReleased,
    #[error("transfer permit identity conflict")]
    Conflict,
    #[error("transfer permit denied")]
    Denied,
    #[error("revocation is waiting for transfer permits")]
    Pending,
}

enum PermitAction<'a> {
    Acquire {
        channel: ChannelPath,
        input: &'a v1::TransferPermit,
        caller: &'a AccessContext,
    },
    Release {
        input: &'a v1::TransferPermit,
    },
    CompleteChange {
        change_id: u64,
    },
}

pub struct PermitCommand<'a> {
    board: &'a str,
    action: PermitAction<'a>,
}

impl<'a> PermitCommand<'a> {
    pub fn acquire(
        board: &'a str,
        input: &'a v1::TransferPermit,
        caller: &'a AccessContext,
    ) -> Result<Self, PermitError> {
        if input.destination_board != board {
            return Err(PermitError::Conflict);
        }
        let channel = ChannelPath::try_from(input.channel.as_option().ok_or(PermitError::Conflict)?)
            .map_err(|_| PermitError::Conflict)?;
        Ok(Self {
            board,
            action: PermitAction::Acquire { channel, input, caller },
        })
    }

    pub fn release(board: &'a str, input: &'a v1::TransferPermit) -> Result<Self, PermitError> {
        if input.destination_board != board {
            return Err(PermitError::Conflict);
        }
        Ok(Self {
            board,
            action: PermitAction::Release { input },
        })
    }

    pub fn complete_change(board: &'a str, change_id: u64) -> Self {
        Self {
            board,
            action: PermitAction::CompleteChange { change_id },
        }
    }
}

impl Board {
    pub fn outstanding_transfer_permits(&self) -> impl Iterator<Item = &v1::TransferPermit> {
        self.view.transfer_permits.values().map(|permit| &permit.raw)
    }
    pub fn pending_changes(&self) -> impl Iterator<Item = u64> {
        self.view.pending_changes.keys().copied()
    }
}

fn same_input(stored: &v1::TransferPermit, input: &v1::TransferPermit) -> bool {
    let mut observed = stored.clone();
    observed.grant_ids.clone_from(&input.grant_ids);
    observed.caller.clone_from(&input.caller);
    observed == *input
}

impl Decider for PermitCommand<'_> {
    type StreamId = str;
    type State = Board;
    type Event = BoardEvent;
    type DecideError = PermitError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        self.board
    }

    fn decide(board: Active<Board>, command: &Self) -> Result<Decision<Self>, PermitError> {
        let state = &board.view;
        let event = match &command.action {
            PermitAction::Acquire { channel, input, caller } => {
                if let Some(stored) = state.transfer_permits.get(&input.transfer_id) {
                    return Err(
                        if same_input(&stored.raw, input)
                            && stored.raw.caller.as_option() == Some(&v1::PermitCaller::from(*caller))
                        {
                            PermitError::AlreadyHeld
                        } else {
                            PermitError::Conflict
                        },
                    );
                }
                if let Some(released) = state.released_transfer_permits.get(&input.transfer_id) {
                    return Err(
                        if same_input(released, input)
                            && released.caller.as_option() == Some(&v1::PermitCaller::from(*caller))
                        {
                            PermitError::AlreadyReleased
                        } else {
                            PermitError::Conflict
                        },
                    );
                }
                if !board.admits_through_pending(caller, channel) {
                    return Err(PermitError::Denied);
                }
                let mut permit = (*input).clone();
                permit.caller = v1::PermitCaller::from(*caller).into();
                permit.grant_ids = board.resolve(caller, channel).grant_ids;
                board_event(v1::TransferPermitAcquired { permit: permit.into() })
            }
            PermitAction::Release { input } => {
                if state
                    .released_transfer_permits
                    .get(&input.transfer_id)
                    .is_some_and(|permit| !same_input(permit, input))
                {
                    return Err(PermitError::Conflict);
                }
                let stored = state
                    .transfer_permits
                    .get(&input.transfer_id)
                    .ok_or(PermitError::AlreadyReleased)?;
                if !same_input(&stored.raw, input) {
                    return Err(PermitError::Conflict);
                }
                board_event(v1::TransferPermitReleased {
                    transfer_id: input.transfer_id.clone(),
                })
            }
            PermitAction::CompleteChange { change_id } => {
                let Some(pending) = state.pending_changes.get(change_id) else {
                    return Err(PermitError::AlreadyReleased);
                };
                if state.pending_changes.first_key_value().map(|(key, _)| key) != Some(change_id)
                    || pending
                        .raw
                        .conflicting_transfers
                        .iter()
                        .any(|id| state.transfer_permits.contains_key(id))
                {
                    return Err(PermitError::Pending);
                }
                let mut batch = pending.raw.changes.clone();
                batch.push(board_event(v1::AuthorizationChangeCompleted { change_id: *change_id }));
                return Ok(Decision::events(Events::from_vec(batch).ok_or(PermitError::Conflict)?));
            }
        };
        Ok(Decision::event(event))
    }
}
