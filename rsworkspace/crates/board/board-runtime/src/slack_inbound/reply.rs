use anyhow::{Context, Result};
use board_domain::{
    slack_inbound::v1,
    thread::{ActorProfile, Content, SlackImportOrigin, ThreadState},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Deserialize, Serialize)]
pub struct SlackReply {
    pub thread: String,
    pub key: String,
    pub origin: SlackImportOrigin,
    pub author: String,
    pub display: ActorProfile,
    pub content: Content,
}

impl SlackReply {
    pub(super) fn already_imported(&self, state: &ThreadState) -> bool {
        state.messages().any(|message| {
            message
                .slack_origin
                .as_option()
                .is_some_and(|metadata| metadata.key == self.key && metadata.origin.as_option() == Some(&self.origin))
        })
    }
}

impl From<&SlackReply> for v1::SlackReply {
    fn from(value: &SlackReply) -> Self {
        Self {
            thread: value.thread.clone(),
            key: value.key.clone(),
            origin: value.origin.clone().into(),
            author: value.author.clone(),
            display: value.display.clone().into(),
            content: value.content.clone().into(),
        }
    }
}

impl TryFrom<&v1::SlackReply> for SlackReply {
    type Error = anyhow::Error;

    fn try_from(value: &v1::SlackReply) -> Result<Self> {
        Ok(Self {
            thread: value.thread.clone(),
            key: value.key.clone(),
            origin: value
                .origin
                .as_option()
                .context("queued Slack reply lacks origin")?
                .clone(),
            author: value.author.clone(),
            display: value
                .display
                .as_option()
                .context("queued Slack reply lacks display")?
                .clone(),
            content: value
                .content
                .as_option()
                .context("queued Slack reply lacks content")?
                .clone(),
        })
    }
}
