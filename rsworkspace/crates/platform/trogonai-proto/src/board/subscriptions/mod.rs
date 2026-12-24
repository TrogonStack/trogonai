mod codec;

pub use crate::r#gen::trogonai::board::subscriptions::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::subscriptions::v1;

pub use codec::{SubscriptionEventPayloadError, SubscriptionStateSnapshotPayloadError, subscription_event_kind};
pub use v1::__buffa::oneof::subscription_event::Event as SubscriptionEventCase;
