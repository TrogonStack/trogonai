use std::num::NonZeroU64;

/// Bounded Agent placement history replay ceiling (plus one for a concurrent append).
pub(super) const HISTORY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(4095);

const _: () = assert!(HISTORY_LIMIT.get() > 0);

/// The owner service decides exactly one event per accepted mutation.
pub(super) const COMMAND_NAMESPACE: uuid::Uuid = uuid::Uuid::from_u128(0xb7d9b633fce14020bfa2a122641eb9ec);
pub(super) const OWNER_SERVICE: &str = "hierarchy-agent-placement";

/// Checkpoint schema for the Agent placement hierarchy feed.
pub(super) const CHECKPOINT_VERSION: &str = "agent-placement-hierarchy/v1";

/// Slots kept free after place/move so a later removal can still append.
pub(super) const REMOVAL_RESERVE: u64 = 1;
