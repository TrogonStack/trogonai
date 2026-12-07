mod codec;

pub use crate::r#gen::trogonai::board::relationships::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::relationships::v1;

pub use codec::{RelationshipEventPayloadError, RelationshipStateSnapshotPayloadError, relationship_event_kind};
pub use v1::__buffa::oneof::relationship_event::Event as RelationshipEventCase;
