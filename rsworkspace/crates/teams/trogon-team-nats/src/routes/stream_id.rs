use std::fmt;

/// One Team's direct-message route stream inside a tenant's route JetStream.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RouteStreamId {
    pub project: String,
    pub team: String,
}

impl RouteStreamId {
    pub(crate) fn new(project: &str, team: &str) -> Result<Self, super::RouteError> {
        if project.is_empty() || team.is_empty() {
            return Err(super::RouteError::InvalidInput);
        }
        Ok(Self {
            project: project.to_owned(),
            team: team.to_owned(),
        })
    }
}

impl fmt::Display for RouteStreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}",
            hex::encode(self.project.as_bytes()),
            hex::encode(self.team.as_bytes())
        )
    }
}
