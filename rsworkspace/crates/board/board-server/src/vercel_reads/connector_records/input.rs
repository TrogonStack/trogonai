use board_domain::{
    board::ChannelPath,
    thread::{
        ActorProfile, ConnectorActor, ConnectorActorInput, ConnectorActorKind, ConnectorLink, ConnectorOrigin,
        ConnectorOriginInput, Labels,
    },
};
use serde::Deserialize;

use super::{INVALID, ReadError, writes};

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Nullable<T> {
    Value(T),
    Null(()),
}

impl<T> Nullable<T> {
    pub(super) fn into_option(self) -> Option<T> {
        match self {
            Self::Value(value) => Some(value),
            Self::Null(()) => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub(super) enum ImportInput {
    Post(Box<PostInput>),
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PostInput {
    pub from: Nullable<String>,
    pub author: AuthorInput,
    pub origin: Option<OriginInput>,
    #[serde(default, deserialize_with = "writes::present")]
    pub source: Option<SourceInput>,
    #[serde(default, deserialize_with = "writes::present")]
    pub channel: Option<ChannelPath>,
    #[serde(default, deserialize_with = "writes::present")]
    pub re: Option<String>,
    #[serde(default, deserialize_with = "writes::present")]
    pub id: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub labels: Labels,
    #[serde(default)]
    pub no_sync: bool,
    #[serde(default)]
    pub attachments: Vec<String>,
    #[serde(default)]
    pub mentioned: Vec<AuthorInput>,
    #[serde(default)]
    pub links: Vec<ConnectorLink>,
    #[serde(default, deserialize_with = "writes::present")]
    pub after: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceInput {
    pub key: String,
    pub channel: String,
    pub thread: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OriginInput {
    #[serde(default, deserialize_with = "writes::present")]
    pub channel: Option<String>,
    pub thread: String,
    pub message: String,
    pub subthread: Nullable<String>,
    pub context: Nullable<String>,
}

impl TryFrom<OriginInput> for ConnectorOrigin {
    type Error = ReadError;

    fn try_from(input: OriginInput) -> Result<Self, Self::Error> {
        ConnectorOriginInput {
            channel: input.channel,
            thread: input.thread,
            message: input.message,
            subthread: input.subthread.into_option(),
            context: input.context.into_option(),
        }
        .try_into()
        .map_err(|_| INVALID)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AuthorInput {
    pub id: String,
    handle: String,
    name: String,
    avatar: Nullable<String>,
    is_bot: bool,
}

impl AuthorInput {
    pub(super) fn actor(self) -> Result<(String, ConnectorActor), ReadError> {
        if self.id.is_empty() || self.id.contains('\0') {
            return Err(INVALID);
        }
        let actor = ConnectorActorInput {
            handle: self.handle,
            profile: ActorProfile {
                name: self.name,
                avatar: self
                    .avatar
                    .into_option()
                    .filter(|avatar| url::Url::parse(avatar).is_ok_and(|url| url.scheme() == "https")),
                workflow_repository: None,
                workflow_repository_id: None,
            },
            kind: if self.is_bot {
                ConnectorActorKind::Bot
            } else {
                ConnectorActorKind::Person
            },
        }
        .try_into()
        .map_err(|_| INVALID)?;
        Ok((self.id, actor))
    }
}
