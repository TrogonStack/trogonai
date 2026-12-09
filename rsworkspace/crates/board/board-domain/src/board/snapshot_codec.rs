use trogon_decider_runtime::{
    InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode, SnapshotType,
    SnapshotTypeName,
};

use super::{Board, BoardStateError, state_v1};

/// A snapshot payload that is either not valid protobuf or not a valid Board.
#[derive(Debug, thiserror::Error)]
pub enum BoardSnapshotDecodeError {
    #[error("board snapshot payload is not valid protobuf: {0}")]
    Proto(#[from] trogonai_proto::board::BoardStateSnapshotPayloadError),
    #[error("board snapshot payload is not a valid board: {0}")]
    Domain(#[from] BoardStateError),
}

impl SnapshotType for Board {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        <state_v1::BoardStateSnapshot as SnapshotType>::snapshot_type()
    }
}

impl SnapshotPayloadEncode for Board {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        self.snapshot_state().encode()
    }
}

impl SnapshotPayloadDecode for Board {
    type Error = BoardSnapshotDecodeError;

    fn decode(payload: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        let state = <state_v1::BoardStateSnapshot as SnapshotPayloadDecode>::decode(payload)?;
        let board = Self::from(state);
        board.validate()?;
        Ok(board)
    }
}
