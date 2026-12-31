use buffa::Message as _;
use trogon_decider_codec::{
    EventIdentity, InvalidSnapshotTypeNameError, SnapshotPayloadData, SnapshotPayloadDecode, SnapshotPayloadEncode,
    SnapshotType, SnapshotTypeName,
};

use super::{TeamEvent, TeamStateSnapshot};
use trogon_decider_codec::protobuf::snapshot_type;

impl EventIdentity for TeamEvent {}

impl SnapshotType for TeamStateSnapshot {
    type Error = InvalidSnapshotTypeNameError;

    fn snapshot_type() -> Result<SnapshotTypeName, Self::Error> {
        snapshot_type::<Self>()
    }
}

impl SnapshotPayloadEncode for TeamStateSnapshot {
    type Error = std::convert::Infallible;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        Ok(self.encode_to_vec())
    }
}

impl SnapshotPayloadDecode for TeamStateSnapshot {
    type Error = buffa::DecodeError;

    fn decode(data: SnapshotPayloadData<'_>) -> Result<Self, Self::Error> {
        Self::decode_from_slice(data.payload)
    }
}
