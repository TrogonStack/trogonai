use std::fmt;

/// One handoff's control stream inside a tenant's control JetStream.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ControlStreamId {
    pub project: String,
    pub team: String,
    pub handoff: String,
}

impl ControlStreamId {
    pub(crate) fn new(project: &str, team: &str, handoff: &str) -> Result<Self, super::ControlError> {
        if project.is_empty() || team.is_empty() || handoff.is_empty() {
            return Err(super::ControlError::Invalid);
        }
        Ok(Self {
            project: project.to_owned(),
            team: team.to_owned(),
            handoff: handoff.to_owned(),
        })
    }
}

impl fmt::Display for ControlStreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}.{}",
            hex::encode(self.project.as_bytes()),
            hex::encode(self.team.as_bytes()),
            hex::encode(self.handoff.as_bytes())
        )
    }
}
