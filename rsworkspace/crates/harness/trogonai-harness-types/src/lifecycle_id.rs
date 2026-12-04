//! Identities of turns, steps and tool calls.

use serde::{Deserialize, Serialize};

use crate::id::ToolCallId;

/// Identity of one turn within a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TurnId(u64);

impl TurnId {
    /// Names a turn by its number.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Identity of one step within a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StepId(u64);

impl StepId {
    /// Names a step by its number.
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    /// The number.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Identity of one tool call, as the transcript refers to it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolLifecycleId {
    /// The turn the call belongs to.
    pub turn: TurnId,
    /// The call, as the provider named it.
    pub call: ToolCallId,
}

impl ToolLifecycleId {
    /// Names a call within a turn.
    #[must_use]
    pub fn new(turn: TurnId, call: ToolCallId) -> Self {
        Self { turn, call }
    }
}

/// Identity of the block several tool calls are drawn inside.
///
/// Tool calls that arrive together are shown as one group anchored on the step
/// that opened it, so a surface can keep them from scattering as each finishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ToolPresentationGroupId {
    /// The turn the group belongs to.
    pub turn: TurnId,
    /// The step the group is drawn against.
    pub anchor_step: StepId,
}

impl ToolPresentationGroupId {
    /// Names a group by the step it hangs from.
    #[must_use]
    pub const fn new(turn: TurnId, anchor_step: StepId) -> Self {
        Self { turn, anchor_step }
    }
}
