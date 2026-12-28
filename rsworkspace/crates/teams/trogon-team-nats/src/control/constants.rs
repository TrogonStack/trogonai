use std::num::NonZeroU64;
use uuid::Uuid;
pub(crate) const PAUSE: &str = "pause";
pub(crate) const RESUME: &str = "resume";
pub(crate) const CANCEL: &str = "cancel";
pub(crate) const REQUEST_REVIEW: &str = "request_review";
pub(crate) const APPROVE_DELIVERY: &str = "approve_delivery";
pub(crate) const APPROVE_TURN_2: &str = "approve_turn_2";
pub(crate) const APPROVE_TURN_3: &str = "approve_turn_3";

pub(crate) const ACTIVE: &str = "active";
pub(crate) const PAUSED: &str = "paused";
pub(crate) const CANCELLED: &str = "cancelled";
pub(crate) const AWAITING_REVIEW: &str = "awaiting_review";

pub(super) const LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(4095);

/// Newest-first page size for operator decision history.
pub(super) const HISTORY_PAGE: usize = 20;

/// Namespace for deriving stable command ids from operator `request_id` values.
pub(super) const COMMAND_NAMESPACE: Uuid = Uuid::from_bytes([
    0x11, 0x8e, 0x4c, 0x2a, 0x9f, 0x70, 0x5b, 0x1d, 0x8c, 0x3e, 0x7a, 0x91, 0x02, 0x64, 0xdf, 0xb5,
]);

pub(crate) const EVENT_TYPE: &str = "trogon.teams.handoff_control.v1.Decision";
