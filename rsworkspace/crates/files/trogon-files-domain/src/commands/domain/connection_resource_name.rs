use std::fmt;

use buffa::MessageField;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as connection_types;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1 as projects;

use super::text::{TextFieldError, bounded_text};
use crate::constants::CONNECTION_SEGMENT_MAX_CHARS;

/// The credentialed connection an import fetches under, named by its custody
/// project and connection id (`projects/{project}/connections/{connection}`).
/// The import records only this name; the worker resolves the connection's
/// current reference at fetch time, because its configuration digest and
/// release change when the connector is upgraded.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ConnectionResourceName {
    project_id: String,
    connection_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectionResourceNameError {
    #[error("connection resource name is missing {0}")]
    Missing(&'static str),
    #[error(transparent)]
    Text(#[from] TextFieldError),
}

impl ConnectionResourceName {
    pub fn new(project_id: impl Into<String>, connection_id: impl Into<String>) -> Result<Self, TextFieldError> {
        Ok(Self {
            project_id: bounded_text("project_id", project_id.into(), CONNECTION_SEGMENT_MAX_CHARS)?,
            connection_id: bounded_text("connection_id", connection_id.into(), CONNECTION_SEGMENT_MAX_CHARS)?,
        })
    }

    pub fn project_id(&self) -> &str {
        &self.project_id
    }

    pub fn connection_id(&self) -> &str {
        &self.connection_id
    }

    pub fn to_proto(&self) -> connection_types::ConnectionResourceName {
        connection_types::ConnectionResourceName {
            resource_parent: MessageField::some(connection_types::ProjectResourceParent {
                project_id: MessageField::some(projects::ProjectId {
                    value: self.project_id.clone(),
                }),
            }),
            connection_id: MessageField::some(connection_types::ConnectionId {
                value: self.connection_id.clone(),
            }),
        }
    }

    /// Whether `proto` names this same connection.
    pub fn matches(&self, proto: &connection_types::ConnectionResourceName) -> bool {
        proto
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .is_some_and(|project| project.value == self.project_id)
            && proto
                .connection_id
                .as_option()
                .is_some_and(|connection| connection.value == self.connection_id)
    }
}

impl TryFrom<&connection_types::ConnectionResourceName> for ConnectionResourceName {
    type Error = ConnectionResourceNameError;

    fn try_from(value: &connection_types::ConnectionResourceName) -> Result<Self, Self::Error> {
        let project_id = value
            .resource_parent
            .as_option()
            .and_then(|parent| parent.project_id.as_option())
            .ok_or(ConnectionResourceNameError::Missing("resource_parent.project_id"))?;
        let connection_id = value
            .connection_id
            .as_option()
            .ok_or(ConnectionResourceNameError::Missing("connection_id"))?;
        Ok(Self::new(project_id.value.clone(), connection_id.value.clone())?)
    }
}

impl fmt::Display for ConnectionResourceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "projects/{}/connections/{}", self.project_id, self.connection_id)
    }
}

#[cfg(test)]
mod tests;
