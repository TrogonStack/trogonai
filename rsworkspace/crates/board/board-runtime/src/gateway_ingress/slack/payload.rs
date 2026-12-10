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
