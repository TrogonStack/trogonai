use board_domain::{
    board::ChannelPath,
    thread::{ActorProfile, ConnectorActor, ConnectorLink, ConnectorOrigin, Labels},
};
use serde::Deserialize;
use std::collections::BTreeMap;
use trogonai_board_threads_proto::threads::v1;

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
    Edit(Box<EditInput>),
    Delete(Box<DeleteInput>),
    React(Box<ReactInput>),
    Labels(Box<LabelsInput>),
    Links(Box<LinksInput>),
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
pub(super) struct ChangedInput {
    pub from: Nullable<String>,
    pub author: AuthorInput,
    #[serde(default, deserialize_with = "writes::present")]
    pub origin: Option<ChangeOriginInput>,
    #[serde(default, deserialize_with = "writes::present")]
    pub message: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct ChangeOriginInput {
    pub thread: String,
    #[serde(default, deserialize_with = "writes::present")]
    pub message: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct EditInput {
    #[serde(flatten)]
    pub changed: ChangedInput,
    pub text: String,
    #[serde(default, deserialize_with = "writes::present")]
    pub source: Option<SourceInput>,
    #[serde(default, deserialize_with = "writes::present")]
    pub revision: Option<u64>,
    #[serde(default)]
    pub mentioned: Vec<AuthorInput>,
}

#[derive(Deserialize)]
pub(super) struct DeleteInput {
    #[serde(flatten)]
    pub changed: ChangedInput,
    #[serde(default, deserialize_with = "writes::present")]
    pub revision: Option<u64>,
}

#[derive(Deserialize)]
pub(super) struct ReactInput {
    #[serde(flatten)]
    pub changed: ChangedInput,
    pub emoji: board_domain::emoji::Emoji,
    #[serde(default)]
    pub remove: bool,
}

#[derive(Deserialize)]
pub(super) struct LabelsInput {
    #[serde(flatten)]
    pub changed: ChangedInput,
    #[serde(default, deserialize_with = "writes::labels")]
    pub set: Labels,
    #[serde(default)]
    pub unset: Vec<String>,
    #[serde(default, rename = "if")]
    pub expected: BTreeMap<String, Option<String>>,
}

#[derive(Deserialize)]
pub(super) struct LinksInput {
    #[serde(flatten)]
    pub changed: ChangedInput,
    pub links: Vec<ConnectorLink>,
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
    #[serde(default, deserialize_with = "writes::labels")]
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
        let bounded =
            |value: &str, min, max| (min..=max).contains(&value.encode_utf16().count()) && !value.contains('\0');
        let subthread = input.subthread.into_option();
        let context = input.context.into_option();
        if !bounded(&input.thread, 3, 300)
            || !bounded(&input.message, 1, 300)
            || input.channel.as_deref().is_some_and(|value| !bounded(value, 3, 300))
            || subthread.as_deref().is_some_and(|value| !bounded(value, 3, 300))
            || context.as_deref().is_some_and(|value| !bounded(value, 0, 300))
        {
            return Err(INVALID);
        }
        Ok(Self {
            channel: input.channel,
            thread: input.thread,
            message: input.message,
            subthread,
            context,
        })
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
        if self.handle.is_empty() || self.handle.contains('\0') || self.name.is_empty() || self.name.contains('\0') {
            return Err(INVALID);
        }
        let avatar = self
            .avatar
            .into_option()
            .filter(|avatar| url::Url::parse(avatar).is_ok_and(|url| url.scheme() == "https"));
        let actor = ConnectorActor {
            handle: self.handle,
            profile: ActorProfile {
                name: self.name,
                avatar,
                workflow_repository: None,
                workflow_repository_id: None,
            }
            .into(),
            kind: if self.is_bot {
                v1::ConnectorActorKind::Bot
            } else {
                v1::ConnectorActorKind::Person
            }
            .into(),
        };
        Ok((self.id, actor))
    }
}
