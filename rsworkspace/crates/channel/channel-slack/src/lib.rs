#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! What the Slack bridge and the Slack media downloader both read from a raw
//! Slack event, kept here so the two cannot disagree: which events speak to
//! the bot, which chat an event belongs to, and its files. The downloader
//! checks a file's chat against the principals the bridge links, so a chat
//! named differently would be checked against the wrong principal.

mod auth;
mod config;
mod constants;
mod event;
mod files;
mod slack_channel_id;
mod slack_ts;

pub use auth::{AuthError, identify_bot};
pub use config::SlackConfig;
pub use event::{Addressed, SlackEvent, peer};
pub use files::{SlackFile, files_of};
pub use slack_channel_id::{SlackChannelId, SlackChannelIdError};
pub use slack_ts::{SlackTs, SlackTsError};
