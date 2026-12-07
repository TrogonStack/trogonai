use board_domain::{
    board::{ChannelPath, ConnectorSyncGrant},
    thread::Labels,
};
use serde::Deserialize;
use serde_json::Value;
use url::Url;

use super::writes::labels;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub(super) enum ImportRequest {
    Post(ImportBody),
    Edit(EditBody),
    #[serde(other)]
    Unsupported,
}

pub(super) fn legacy_shape(body: &Value) -> bool {
    match serde_json::from_value::<ImportRequest>(body.clone()) {
        Ok(ImportRequest::Post(input)) => {
            input.labels.is_empty()
                && input
                    .origin
                    .as_ref()
                    .is_none_or(|origin| origin.subthread.is_none() && origin.context.is_none())
        }
        Ok(ImportRequest::Edit(_)) => true,
        _ => false,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ImportBody {
    pub(super) re: Option<String>,
    pub(super) channel: Option<ChannelPath>,
    pub(super) from: String,
    pub(super) source: Source,
    pub(super) id: String,
    pub(super) text: String,
    #[serde(default, deserialize_with = "labels")]
    pub(super) labels: Labels,
    pub(super) author: Author,
    pub(super) origin: Option<Origin>,
    #[serde(default)]
    pub(super) no_sync: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditBody {
    pub(super) from: String,
    pub(super) author: Author,
    pub(super) origin: EditOrigin,
    pub(super) source: Option<Source>,
    pub(super) text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditOrigin {
    pub(super) thread: String,
    pub(super) message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    pub(super) key: String,
    pub(super) channel: String,
    pub(super) thread: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Author {
    pub(super) id: String,
    handle: String,
    pub(super) name: String,
    pub(super) avatar: Option<String>,
    #[serde(rename = "isBot")]
    _is_bot: bool,
}

impl Author {
    pub(super) fn valid_for(&self, key: &str) -> bool {
        self.id
            .strip_prefix(key)
            .and_then(|id| id.strip_prefix(":user:"))
            .is_some_and(|id| slack_id(id, b"UWB"))
            && bounded_text(&self.name, 256)
            && bounded_text(&self.handle, 256)
            && self.avatar.as_ref().is_none_or(|avatar| {
                avatar.len() <= 2048
                    && Url::parse(avatar).is_ok_and(|url| {
                        url.scheme() == "https"
                            && url.host().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Origin {
    pub(super) channel: String,
    pub(super) thread: String,
    pub(super) message: String,
    pub(super) subthread: Option<String>,
    pub(super) context: Option<String>,
}

fn slack_id(value: &str, prefixes: &[u8]) -> bool {
    (2..=32).contains(&value.len())
        && value.as_bytes().first().is_some_and(|byte| prefixes.contains(byte))
        && value
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

pub(super) fn timestamp(value: &str) -> bool {
    value.split_once('.').is_some_and(|(seconds, fraction)| {
        (1..=16).contains(&seconds.len())
            && fraction.len() == 6
            && seconds
                .bytes()
                .chain(fraction.bytes())
                .all(|byte| byte.is_ascii_digit())
    })
}

pub(super) fn external_thread(value: &str) -> Option<(&str, &str)> {
    let (channel, time) = value.rsplit_once(':')?;
    let (key, id) = channel.split_once(':')?;
    (ConnectorSyncGrant::valid_key(key) && slack_id(id, b"CG") && timestamp(time)).then_some((key, channel))
}

pub(super) fn bounded_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.encode_utf16().count() <= max && !value.chars().any(char::is_control)
}
