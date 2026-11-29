#[cfg(test)]
mod tests;

use std::num::NonZeroUsize;

/// How many turns a bridge runs at once, across every chat. Lanes keep one
/// chat's turns in order but put no bound on how many chats prompt the agent
/// together; a burst across many chats would otherwise open that many turns
/// at once. Turns past the limit wait, in the order they became due.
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
    /// Enough for a team's chats to be answered side by side, few enough that
    /// one agent is not handed a crowd.
    fn default() -> Self {
        Self(NonZeroUsize::new(16).unwrap_or(NonZeroUsize::MIN))
    }
}

impl std::str::FromStr for TurnLimit {
    type Err = std::num::ParseIntError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        raw.trim().parse().map(Self)
    }
}
