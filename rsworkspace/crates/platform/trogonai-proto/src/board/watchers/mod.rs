mod codec;

pub use crate::r#gen::trogonai::board::watchers::v1;

pub use codec::DeadLetterEventPayloadError;
pub use v1::__buffa::oneof::dead_letter_event::Event as DeadLetterEventCase;
