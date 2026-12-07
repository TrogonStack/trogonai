pub mod artifacts;
mod codec;

pub use crate::r#gen::trogonai::board::board::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::board::v1;

pub use codec::{BoardEventPayloadError, BoardStateSnapshotPayloadError, board_event_kind, board_event_type_kind};
pub use v1::__buffa::oneof::board_event::Event as BoardEventCase;
