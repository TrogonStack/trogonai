//! Who is watching a terminal session, and who may type into it.

use serde::{Deserialize, Serialize};

/// Who is waiting on a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    /// Nobody in particular.
    #[default]
    Background,
    /// The model, until the session reaches what it is waiting for.
    AgentWait,
    /// A person, who has the terminal in front of them.
    UserTakeover,
}

/// Who is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorRole {
    /// A person.
    Human,
    /// The model.
    Agent,
}

/// Who may write to a terminal session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteLease {
    /// Nobody.
    #[default]
    None,
    /// A person.
    Human,
    /// The model.
    Agent,
}

/// A person took the terminal over without the write lease, or holds the lease
/// without having taken it over.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a person holds the terminal exactly when they hold the right to type into it")]
pub struct InvalidAttentionStateError;

/// The name [`InvalidAttentionStateError`] had before every error type ended in `Error`.
pub type InvalidAttentionState = InvalidAttentionStateError;

/// Who is watching a terminal session and who may type into it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(try_from = "AttentionStateWire", into = "AttentionStateWire")]
pub struct AttentionState {
    attention: Attention,
    write_lease: WriteLease,
}

impl AttentionState {
    /// The state where nobody in particular is watching and nobody may type.
    #[must_use]
    pub const fn idle() -> Self {
        Self {
            attention: Attention::Background,
            write_lease: WriteLease::None,
        }
    }

    /// A state, if the two halves are a state at all.
    ///
    /// # Errors
    ///
    /// [`InvalidAttentionStateError`] when a person has taken the terminal over
    /// without the write lease, or holds the lease without having taken it
    /// over. The two go together: taking a terminal over is what holding the
    /// right to type into it means.
    pub const fn new(attention: Attention, write_lease: WriteLease) -> Result<Self, InvalidAttentionStateError> {
        let taken_over = matches!(attention, Attention::UserTakeover);
        let held_by_person = matches!(write_lease, WriteLease::Human);
        if taken_over == held_by_person {
            Ok(Self { attention, write_lease })
        } else {
            Err(InvalidAttentionStateError)
        }
    }

    /// Who is watching.
    #[must_use]
    pub const fn attention(self) -> Attention {
        self.attention
    }

    /// Who may type.
    #[must_use]
    pub const fn write_lease(self) -> WriteLease {
        self.write_lease
    }

    /// The state after `actor` gives up whatever it holds.
    ///
    /// Only what that actor holds: the terminal's own life is not this
    /// question, and a person giving up the terminal says nothing about what
    /// the model was waiting for.
    #[must_use]
    pub const fn cancelled_by(self, actor: ActorRole) -> Self {
        let (attention, write_lease) = match actor {
            ActorRole::Human => (
                match self.attention {
                    Attention::UserTakeover => Attention::Background,
                    kept => kept,
                },
                match self.write_lease {
                    WriteLease::Human => WriteLease::None,
                    kept => kept,
                },
            ),
            ActorRole::Agent => (
                match self.attention {
                    Attention::AgentWait => Attention::Background,
                    kept => kept,
                },
                match self.write_lease {
                    WriteLease::Agent => WriteLease::None,
                    kept => kept,
                },
            ),
        };
        Self { attention, write_lease }
    }
}

/// A state as it is written down, which is two halves and no promise.
#[derive(Serialize, Deserialize)]
struct AttentionStateWire {
    attention: Attention,
    write_lease: WriteLease,
}

impl TryFrom<AttentionStateWire> for AttentionState {
    type Error = InvalidAttentionStateError;

    fn try_from(wire: AttentionStateWire) -> Result<Self, Self::Error> {
        Self::new(wire.attention, wire.write_lease)
    }
}

impl From<AttentionState> for AttentionStateWire {
    fn from(state: AttentionState) -> Self {
        Self {
            attention: state.attention,
            write_lease: state.write_lease,
        }
    }
}

#[cfg(test)]
mod tests;
