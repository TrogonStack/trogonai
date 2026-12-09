mod codec;

pub use crate::r#gen::trogonai::board::slack_inbound::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::slack_inbound::v1;

pub use codec::{SlackInboundEventPayloadError, SlackInboundStateSnapshotPayloadError, slack_inbound_event_kind};
pub use v1::__buffa::oneof::slack_inbound_event::Event as SlackInboundEventCase;
