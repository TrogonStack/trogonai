use std::collections::BTreeMap;

use serde::Deserialize;

use crate::SandboxState;

/// The part of a Daytona sandbox the worker reads. Every field has a default, so a sparse answer still parses.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxRecord {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub state: Option<SandboxState>,
    /// The state Daytona is moving the sandbox to. Daytona names it with the state names, so a deletion Daytona
    /// accepted reads as [`SandboxState::Destroyed`], and a name the worker does not know as
    /// [`SandboxState::Unknown`].
    #[serde(default)]
    pub desired_state: Option<SandboxState>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub error_reason: Option<String>,
    /// The organization that owns the sandbox.
    #[serde(default)]
    pub organization_id: Option<String>,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

impl SandboxRecord {
    /// Whether the sandbox still exists and nobody has asked Daytona to delete it.
    pub fn is_live(&self) -> bool {
        self.state != Some(SandboxState::Destroyed) && self.desired_state != Some(SandboxState::Destroyed)
    }

    /// Whether the sandbox carries every one of `labels` with the same value.
    pub fn carries(&self, labels: &BTreeMap<String, String>) -> bool {
        labels.iter().all(|(key, value)| self.labels.get(key) == Some(value))
    }
}
