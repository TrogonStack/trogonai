use serde::{Deserialize, Serialize};

use super::{PersonId, ToolPermissionDecision, ToolPermissionScope, UnixMillis};

/// Ordered history of one tool-permission stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum ToolPermissionEvent {
    Requested(ToolPermissionRequested),
    Decided(ToolPermissionDecided),
    Withdrawn(ToolPermissionWithdrawn),
    Consumed(ToolPermissionConsumed),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolPermissionRequested {
    pub scope: ToolPermissionScope,
    pub revision: u64,
    pub requested_at: UnixMillis,
    pub expires_at: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolPermissionDecided {
    pub scope: ToolPermissionScope,
    pub revision: u64,
    pub person_id: PersonId,
    pub decision: ToolPermissionDecision,
    pub decided_at: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolPermissionWithdrawn {
    pub scope: ToolPermissionScope,
    pub revision: u64,
    pub withdrawn_at: UnixMillis,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolPermissionConsumed {
    pub scope: ToolPermissionScope,
    pub revision: u64,
    pub consumed_at: UnixMillis,
}

impl ToolPermissionEvent {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Requested(event) => event.revision,
            Self::Decided(event) => event.revision,
            Self::Withdrawn(event) => event.revision,
            Self::Consumed(event) => event.revision,
        }
    }

    pub fn scope(&self) -> &ToolPermissionScope {
        match self {
            Self::Requested(event) => &event.scope,
            Self::Decided(event) => &event.scope,
            Self::Withdrawn(event) => &event.scope,
            Self::Consumed(event) => &event.scope,
        }
    }
}
