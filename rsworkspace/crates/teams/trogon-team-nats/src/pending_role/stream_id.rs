use std::fmt;

use super::PendingRoleError;
use super::types::PendingRoleKey;

/// One pending-role request stream inside a tenant's queue JetStream.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct PendingRoleStreamId {
    pub key: PendingRoleKey,
}

impl PendingRoleStreamId {
    pub(crate) fn new(key: PendingRoleKey) -> Result<Self, PendingRoleError> {
        key.validate()?;
        Ok(Self { key })
    }
}

impl fmt::Display for PendingRoleStreamId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}.{}.{}",
            hex::encode(self.key.project_id.as_bytes()),
            hex::encode(self.key.team_id.as_bytes()),
            hex::encode(self.key.sender_peer_id.as_bytes()),
            hex::encode(self.key.request_id.as_bytes())
        )
    }
}
