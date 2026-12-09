use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::ActorProfile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorActorKind {
    Person,
    Bot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ConnectorActorInput")]
pub struct ConnectorActor {
    handle: String,
    profile: ActorProfile,
    kind: ConnectorActorKind,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ConnectorActorInput {
    pub handle: String,
    pub profile: ActorProfile,
    pub kind: ConnectorActorKind,
}

#[derive(Debug, Error)]
#[error("invalid connector actor")]
pub struct ConnectorActorError;

impl TryFrom<ConnectorActorInput> for ConnectorActor {
    type Error = ConnectorActorError;
    fn try_from(mut input: ConnectorActorInput) -> Result<Self, Self::Error> {
        if input.handle.is_empty()
            || input.handle.contains('\0')
            || input.profile.name.is_empty()
            || input.profile.name.contains('\0')
            || input.profile.workflow_repository.is_some()
            || input.profile.workflow_repository_id.is_some()
        {
            return Err(ConnectorActorError);
        }
        input.profile.avatar = input
            .profile
            .avatar
            .filter(|avatar| url::Url::parse(avatar).is_ok_and(|url| url.scheme() == "https"));
        Ok(Self {
            handle: input.handle,
            profile: input.profile,
            kind: input.kind,
        })
    }
}

impl ConnectorActor {
    pub fn handle(&self) -> &str {
        &self.handle
    }
    pub fn profile(&self) -> &ActorProfile {
        &self.profile
    }
    pub fn kind(&self) -> ConnectorActorKind {
        self.kind
    }
}
