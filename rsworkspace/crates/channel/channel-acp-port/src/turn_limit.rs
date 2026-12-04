#[cfg(test)]
mod tests;

use std::num::NonZeroUsize;

use crate::constants::DEFAULT_MAX_CONCURRENT_TURNS;

/// How many turns a bridge runs at once, across every chat. Lanes keep one
/// chat's turns in order but put no bound on how many chats prompt the agent
/// together; a burst across many chats would otherwise open that many turns
/// at once. Turns past the limit wait, in the order they became due. The
/// limit is per bridge process: two bridges, or two replicas sharing a
/// durable, against one agent each run up to their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnLimit(NonZeroUsize);

impl TurnLimit {
    pub const fn new(limit: NonZeroUsize) -> Self {
        Self(limit)
    }

    pub fn get(self) -> usize {
        self.0.get()
    }
}

impl Default for TurnLimit {
    fn default() -> Self {
        Self(DEFAULT_MAX_CONCURRENT_TURNS)
    }
}

impl std::str::FromStr for TurnLimit {
    type Err = std::num::ParseIntError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        raw.parse().map(Self)
    }
}
