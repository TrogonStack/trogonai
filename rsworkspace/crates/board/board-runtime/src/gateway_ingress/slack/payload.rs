use std::cmp::Ordering;

use serde::Deserialize;

use super::config::SlackTeamConfig;

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SlackEnvelope {
    #[serde(default)]
    pub(crate) team_id: Option<String>,
    #[serde(default)]
    pub(crate) event: Option<SlackEvent>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum SlackEvent {
    Message(SlackMessageEvent),
    ReactionAdded(SlackReactionEvent),
    ReactionRemoved(SlackReactionEvent),
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SlackMessageEvent {
    #[serde(default)]
    pub(crate) subtype: Option<String>,
    #[serde(default)]
    pub(crate) channel: Option<String>,
    #[serde(default)]
    pub(crate) user: Option<String>,
    #[serde(default)]
    pub(crate) bot_id: Option<String>,
    #[serde(default)]
    pub(crate) text: Option<String>,
    #[serde(default)]
    pub(crate) ts: Option<String>,
    #[serde(default)]
    pub(crate) thread_ts: Option<String>,
    #[serde(default)]
    pub(crate) edited: Option<SlackEdited>,
    #[serde(default)]
    pub(crate) message: Option<Box<SlackMessageEvent>>,
    #[serde(default)]
    pub(crate) previous_message: Option<Box<SlackMessageEvent>>,
    #[serde(default)]
    pub(crate) deleted_ts: Option<String>,
    #[serde(default)]
    pub(crate) event_ts: Option<String>,
    #[serde(default, deserialize_with = "lenient_items")]
    pub(crate) files: Vec<SlackFile>,
    #[serde(default, deserialize_with = "lenient_items")]
    pub(crate) attachments: Vec<SlackAttachment>,
}

/// A file a Slack message shares. Board keeps it as a reference only.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SlackFile {
    #[serde(default)]
    pub(crate) id: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) mimetype: Option<String>,
    #[serde(default)]
    pub(crate) size: Option<u64>,
    #[serde(default)]
    pub(crate) url_private: Option<String>,
    #[serde(default)]
    pub(crate) permalink: Option<String>,
    #[serde(default)]
    pub(crate) mode: Option<String>,
    /// Set for a link to a file kept outside Slack.
    #[serde(default)]
    pub(crate) is_external: bool,
}

impl SlackFile {
    pub(crate) fn display_name(&self) -> &str {
        [self.name.as_deref(), self.title.as_deref()]
            .into_iter()
            .flatten()
            .find(|name| !name.is_empty())
            .unwrap_or("file")
    }
}

/// A legacy attachment: Slack uses these for message unfurls and forwards.
#[derive(Clone, Debug, Default, Deserialize)]
pub(crate) struct SlackAttachment {
    #[serde(default)]
    pub(crate) is_msg_unfurl: bool,
    #[serde(default)]
    pub(crate) is_share: bool,
    #[serde(default)]
    pub(crate) from_url: Option<String>,
    #[serde(default)]
    pub(crate) original_url: Option<String>,
    #[serde(default)]
    pub(crate) channel_id: Option<String>,
    #[serde(default, deserialize_with = "loose_ts")]
    pub(crate) ts: Option<String>,
    #[serde(default)]
    pub(crate) author_name: Option<String>,
    #[serde(default)]
    pub(crate) author_subname: Option<String>,
    #[serde(default)]
    pub(crate) author_id: Option<String>,
    #[serde(default)]
    pub(crate) text: Option<String>,
    #[serde(default, deserialize_with = "lenient_items")]
    pub(crate) files: Vec<SlackFile>,
}

/// The items of a list that read as `T`. Apps and bots write a message's
/// files and attachments, so one malformed item is skipped rather than
/// failing the whole message.
fn lenient_items<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(match Option::<serde_json::Value>::deserialize(deserializer)? {
        Some(serde_json::Value::Array(items)) => items
            .into_iter()
            .filter_map(|item| serde_json::from_value(item).ok())
            .collect(),
        _ => Vec::new(),
    })
}

/// Slack writes an attachment's `ts` as a string or as a bare number. A
/// number reads in the string form, `seconds.micros` with six fraction
/// digits, so it matches the ts a permalink names.
fn loose_ts<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match Option::<serde_json::Value>::deserialize(deserializer)? {
        Some(serde_json::Value::String(ts)) => Some(ts),
        Some(serde_json::Value::Number(number)) => {
            let ts = number.to_string();
            let (seconds, fraction) = ts.split_once('.').unwrap_or((ts.as_str(), ""));
            if !seconds.is_empty()
                && seconds.bytes().all(|byte| byte.is_ascii_digit())
                && fraction.len() <= 6
                && fraction.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Ok(Some(format!("{seconds}.{fraction:0<6}")));
            }
            Some(ts)
        }
        _ => None,
    })
}

impl SlackMessageEvent {
    pub(crate) fn is_bot_echo(&self, team: &SlackTeamConfig) -> bool {
        team.is_bot_echo(self.user.as_deref(), self.bot_id.as_deref())
            || self
                .message
                .as_deref()
                .is_some_and(|message| team.is_bot_echo(message.user.as_deref(), message.bot_id.as_deref()))
            || self
                .previous_message
                .as_deref()
                .is_some_and(|message| team.is_bot_echo(message.user.as_deref(), message.bot_id.as_deref()))
    }
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SlackEdited {
    pub(crate) ts: String,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SlackReactionEvent {
    pub(crate) user: String,
    pub(crate) reaction: String,
    pub(crate) item: SlackReactionItem,
}

#[derive(Clone, Debug, Deserialize)]
pub(crate) struct SlackReactionItem {
    #[serde(rename = "type")]
    pub(crate) kind: String,
    pub(crate) channel: String,
    pub(crate) ts: String,
}

#[derive(Clone, Debug)]
pub(crate) struct SlackTimestamp {
    raw: String,
    seconds: u64,
    fraction: u32,
}

impl SlackTimestamp {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        let (seconds, fraction) = value.split_once('.')?;
        let fraction_len = fraction.len();
        if seconds.is_empty()
            || seconds.len() > 20
            || !seconds.bytes().all(|byte| byte.is_ascii_digit())
            || fraction.is_empty()
            || fraction.len() > 6
            || !fraction.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        let seconds = seconds.parse().ok()?;
        let mut fraction = fraction.parse::<u32>().ok()?;
        for _ in fraction_len..6 {
            fraction = fraction.checked_mul(10)?;
        }
        Some(Self {
            raw: value.to_owned(),
            seconds,
            fraction,
        })
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.raw
    }
}

impl PartialEq for SlackTimestamp {
    fn eq(&self, other: &Self) -> bool {
        self.seconds == other.seconds && self.fraction == other.fraction
    }
}

impl Eq for SlackTimestamp {}

impl Ord for SlackTimestamp {
    fn cmp(&self, other: &Self) -> Ordering {
        self.seconds
            .cmp(&other.seconds)
            .then_with(|| self.fraction.cmp(&other.fraction))
    }
}

impl PartialOrd for SlackTimestamp {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
