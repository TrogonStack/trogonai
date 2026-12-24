mod codec;

pub use crate::r#gen::trogonai::board::schedules::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::schedules::v1;

pub use codec::{ScheduleEventPayloadError, ScheduleStateSnapshotPayloadError, schedule_event_kind};
pub use v1::__buffa::oneof::schedule_event::Event as ScheduleEventCase;
