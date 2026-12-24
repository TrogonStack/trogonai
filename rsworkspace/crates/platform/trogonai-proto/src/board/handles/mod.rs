mod codec;

pub use crate::r#gen::trogonai::board::handles::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::handles::v1;

pub use codec::{HandleEventPayloadError, HandleStateSnapshotPayloadError, handle_event_kind};
pub use v1::__buffa::oneof::handle_event::Event as HandleEventCase;
