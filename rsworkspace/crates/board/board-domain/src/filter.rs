use crate::board::{BoardEvent, ChannelPath, ChannelPattern};
use crate::thread::{Labels, Message, ThreadEvent};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, str::FromStr};

pub struct LabelFilter {
    key: String,
    values: Option<Vec<String>>,
}

#[derive(Debug, thiserror::Error)]
#[error("invalid label filter key")]
pub struct InvalidLabelFilter;

impl FromStr for LabelFilter {
    type Err = InvalidLabelFilter;

    fn from_str(term: &str) -> Result<Self, Self::Err> {
        Self::parse(term, |key| {
            key.as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_.-".contains(&byte))
        })
    }
}

impl LabelFilter {
    pub fn parse_native(term: &str) -> Result<Self, InvalidLabelFilter> {
        Self::parse(term, |key| !key.is_empty() && !key.chars().any(char::is_whitespace))
    }

    fn parse(term: &str, valid_key: impl FnOnce(&str) -> bool) -> Result<Self, InvalidLabelFilter> {
        let (key, values) = term.split_once('=').map_or((term, None), |(key, values)| {
            (key, Some(values.split('|').map(str::to_owned).collect()))
        });
        if !valid_key(key) {
            return Err(InvalidLabelFilter);
        }
        Ok(Self {
            key: key.to_owned(),
            values,
        })
    }

    pub fn is_task(&self) -> bool {
        self.key == "board.task"
    }

    fn matches_value(&self, value: &str) -> bool {
        self.values
            .as_ref()
            .is_none_or(|values| values.iter().any(|wanted| wanted == value))
    }

    pub fn matches(&self, message: &Message) -> bool {
        !message.is_deleted()
            && message
                .labels
                .get(&self.key)
                .is_some_and(|value| self.matches_value(value))
    }

    pub fn matches_task(&self, root: &Message, state: Option<&str>) -> bool {
        if self.is_task() {
            !root.is_deleted() && state.is_some_and(|state| self.matches_value(state))
        } else {
            self.matches(root)
        }
    }

    pub fn matches_in_thread(&self, root: &Message, message: &Message, task: Option<&str>) -> bool {
        if self.is_task() {
            self.matches_task(root, task)
        } else {
            self.matches(message) || self.matches(root)
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventFilter {
    pub channel: Option<ChannelPattern>,
    pub thread: Option<String>,
    pub labels: Labels,
    pub mention: Option<String>,
    pub author: Option<String>,
    pub text: Option<String>,
    pub kinds: BTreeSet<String>,
    pub task_states: BTreeSet<String>,
    pub include_bookkeeping: bool,
}

impl EventFilter {
    fn matches_kind(&self, kind: &str) -> bool {
        (self.include_bookkeeping || kind != "task.renewed") && (self.kinds.is_empty() || self.kinds.contains(kind))
    }

    fn matches_channel(&self, channel: &ChannelPath) -> bool {
        self.channel.as_ref().is_none_or(|pattern| pattern.matches(channel))
    }

    pub fn matches_board(&self, event: &BoardEvent, actor: Option<&str>) -> bool {
        self.matches_kind(event.kind())
            && self.thread.is_none()
            && self.labels.is_empty()
            && self.mention.is_none()
            && self.author.as_deref().is_none_or(|wanted| Some(wanted) == actor)
            && self.text.is_none()
            && self.task_states.is_empty()
            && match event {
                BoardEvent::ChannelCreated { path } => self.matches_channel(path),
                _ => self.channel.is_none(),
            }
    }

    pub fn matches_schedule(&self, kind: &str, channel: &ChannelPath, actor: Option<&str>) -> bool {
        self.matches_kind(kind)
            && self.matches_channel(channel)
            && self.thread.is_none()
            && self.labels.is_empty()
            && self.mention.is_none()
            && self.author.as_deref().is_none_or(|wanted| Some(wanted) == actor)
            && self.text.is_none()
            && self.task_states.is_empty()
    }

    pub fn matches_metadata(&self, kind: &str, actor: Option<&str>) -> bool {
        self.matches_kind(kind)
            && self.channel.is_none()
            && self.thread.is_none()
            && self.labels.is_empty()
            && self.mention.is_none()
            && self.text.is_none()
            && self.task_states.is_empty()
            && self.author.as_deref().is_none_or(|author| Some(author) == actor)
    }
    pub fn matches_issue(&self, kind: &str, issue: &crate::issue::Issue, actor: &str) -> bool {
        self.matches_kind(kind)
            && self.matches_channel(&issue.data.channel)
            && self.thread.as_ref().is_none_or(|id| id == &issue.id)
            && self.author.as_deref().is_none_or(|a| a == actor)
            && self
                .text
                .as_ref()
                .is_none_or(|text| issue.data.title.contains(text) || issue.data.body.contains(text))
            && self.mention.as_ref().is_none_or(|who| {
                !issue.silent_mentions.contains(who) && crate::thread::mentioned_handles(&issue.data.body).contains(who)
            })
            && self
                .labels
                .iter()
                .all(|(label, value)| value.is_empty() && issue.data.labels.contains(label))
            && self.task_states.is_empty()
    }

    pub fn matches_thread(&self, event: &ThreadEvent, channel: &ChannelPath) -> bool {
        let labels = event.effective_labels();
        self.matches_kind(event.change.kind())
            && self.matches_channel(channel)
            && self.thread.as_ref().is_none_or(|id| id == &event.thread_id)
            && self.labels.iter().all(|(key, value)| labels.get(key) == Some(value))
            && self
                .mention
                .as_ref()
                .is_none_or(|handle| event.message.mentions.contains(handle))
            && self
                .author
                .as_ref()
                .is_none_or(|author| &event.message.author == author)
            && self.text.as_ref().is_none_or(|needle| {
                event
                    .message
                    .content
                    .as_ref()
                    .is_some_and(|content| content.markdown.contains(needle))
            })
            && (self.task_states.is_empty()
                || event
                    .task
                    .as_ref()
                    .is_some_and(|task| self.task_states.contains(task.status().as_str())))
    }
}
