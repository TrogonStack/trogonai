//! Read side of the retired per-Board KV queue, kept only to drain it.

use board_domain::{
    board::{ChannelPath, v1 as board_v1},
    slack_inbound::{ReplyReceived, v1},
    watcher::Owner,
};
use serde::Deserialize;

use super::reply::SlackReply;

#[derive(Deserialize)]
pub(super) struct LegacyPending {
    id: String,
    owner: Owner,
    channel: ChannelPath,
    pub(super) reply: SlackReply,
}

impl From<&LegacyPending> for ReplyReceived {
    fn from(value: &LegacyPending) -> Self {
        Self {
            id: value.id.clone(),
            reply: v1::SlackReply::from(&value.reply).into(),
            owner: board_v1::Owner::from(&value.owner).into(),
            channel: board_v1::ChannelPath::from(&value.channel).into(),
        }
    }
}
