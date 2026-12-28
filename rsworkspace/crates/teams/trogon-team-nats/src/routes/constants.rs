use std::num::NonZeroU64;
use uuid::Uuid;

/// Bounded Team route history replay ceiling (plus one for a concurrent append).
pub(super) const LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(4095);

/// Namespace for deriving stable command ids from route `request_id` values.
pub(super) const COMMAND_NAMESPACE: Uuid = Uuid::from_bytes([
    0x2a, 0x7c, 0x91, 0x4e, 0xb3, 0x58, 0x4d, 0x6f, 0x9a, 0x12, 0xc8, 0x05, 0x77, 0xe1, 0x3d, 0x40,
]);

pub(crate) const EVENT_TYPE: &str = "trogon.teams.team_route.v1.Decision";
