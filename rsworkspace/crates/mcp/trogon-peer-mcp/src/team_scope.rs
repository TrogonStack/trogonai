use std::fmt;

use crate::team_opaque::{OpaqueId, OpaqueIdError};

/// Trusted Project and Team selectors for opt-in Team tools. Never taken from tool arguments.
#[derive(Clone, PartialEq, Eq)]
pub struct TeamProjectScope {
    project_id: OpaqueId,
    team_id: OpaqueId,
}

impl TeamProjectScope {
    pub fn new(project_id: impl Into<String>, team_id: impl Into<String>) -> Result<Self, OpaqueIdError> {
        Ok(Self {
            project_id: OpaqueId::new(project_id)?,
            team_id: OpaqueId::new(team_id)?,
        })
    }

    pub fn project_id(&self) -> &str {
        self.project_id.as_str()
    }

    pub fn team_id(&self) -> &str {
        self.team_id.as_str()
    }
}

impl fmt::Debug for TeamProjectScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TeamProjectScope")
            .field("project_bytes", &self.project_id.as_str().len())
            .field("team_bytes", &self.team_id.as_str().len())
            .finish_non_exhaustive()
    }
}
