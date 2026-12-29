use std::num::NonZeroU64;
use trogon_team::TeamState;

// Each revision before the last allowed addition, except creation, can add at
// most one member. Reserve exactly enough room to remove every such member.
pub(crate) const ADD_REPLAY_LIMIT: NonZeroU64 = NonZeroU64::MIN.saturating_add(TeamState::LAST_ADDITION_REVISION - 2);
pub(crate) const REMOVE_REPLAY_LIMIT: NonZeroU64 = ADD_REPLAY_LIMIT.saturating_add(ADD_REPLAY_LIMIT.get());
