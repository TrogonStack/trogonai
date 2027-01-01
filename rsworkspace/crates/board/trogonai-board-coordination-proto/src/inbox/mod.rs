mod codec;

pub use crate::r#gen::trogonai::board::inbox::v1;

pub use codec::{InboxEventPayloadError, inbox_event_kind};
pub use v1::__buffa::oneof::inbox_event::Event as InboxEventCase;
