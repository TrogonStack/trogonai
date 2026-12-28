use serde::{Deserialize, Serialize};

use super::{InputScope, PersonId, SessionInputDecision, UnixMillis};

/// Ordered history of one Session input stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum InputEvent {
    Requested(InputRequested),
    Answered(InputAnswered),
    Withdrawn(InputWithdrawn),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputRequested {
    pub scope: InputScope,
    pub revision: u64,
    pub requested_at: UnixMillis,
    pub expires_at: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputAnswered {
    pub scope: InputScope,
    pub revision: u64,
    pub person_id: PersonId,
    pub decision: SessionInputDecision,
    pub decided_at: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputWithdrawn {
    pub scope: InputScope,
    pub revision: u64,
    pub withdrawn_at: UnixMillis,
}

impl InputEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Requested(event) => event.revision,
            Self::Answered(event) => event.revision,
            Self::Withdrawn(event) => event.revision,
        }
    }

    pub fn scope(&self) -> &InputScope {
        match self {
            Self::Requested(event) => &event.scope,
            Self::Answered(event) => &event.scope,
            Self::Withdrawn(event) => &event.scope,
        }
    }
}
