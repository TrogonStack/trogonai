mod codec;

pub use crate::r#gen::trogonai::board::reservations::state::v1 as state_v1;
pub use crate::r#gen::trogonai::board::reservations::v1;

pub use codec::{ReservationEventPayloadError, ReservationStateSnapshotPayloadError, reservation_event_kind};
pub use v1::__buffa::oneof::reservation_event::Event as ReservationEventCase;
