mod codec;
pub mod legacy_json;

pub use crate::r#gen::trogonai::board::artifacts::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::artifacts::v1;

pub use codec::{
    ArtifactEventDecodeError, ArtifactEventPayloadError, ArtifactsStateSnapshotPayloadError, artifact_event_kind,
};
pub use v1::__buffa::oneof::artifact_outcome::Outcome as ArtifactOutcomeCase;
