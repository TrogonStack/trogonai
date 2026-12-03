use anyhow::Result;
use board_domain::board::Principal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::PullWatchers;

pub struct InboxPushInput {
    pub platform_id: String,
    pub channel: String,
    pub thread: String,
    pub event: Value,
    pub raw_json: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct InboxEvent {
    pub id: String,
    pub key: String,
    pub channel: String,
    pub thread: String,
    pub event: Value,
    pub raw_json: Option<String>,
    pub received_at_ms: u64,
}

pub struct InboxMatch {
    pub event: InboxEvent,
    pub lease: String,
    pub attempt: u8,
}

#[derive(Clone, Copy)]
pub enum InboxDisposition {
    Complete,
    Retry,
}

impl PullWatchers {
    pub async fn push_inbox(
        &self,
        _board: &str,
        _owner: &Principal,
        _key: &str,
        _events: Vec<InboxPushInput>,
        _now: u64,
    ) -> Result<()> {
        anyhow::bail!("sync inbox is unavailable")
    }

    pub async fn pull_inbox(
        &self,
        _board: &str,
        _owner: &Principal,
        _key: &str,
        _limit: usize,
        _now: u64,
    ) -> Result<Vec<InboxMatch>> {
        anyhow::bail!("sync inbox is unavailable")
    }

    pub async fn ack_inbox(
        &self,
        _board: &str,
        _owner: &Principal,
        _key: &str,
        _id: &str,
        _token: &str,
        _disposition: InboxDisposition,
        _now: u64,
    ) -> Result<()> {
        anyhow::bail!("sync inbox is unavailable")
    }

    pub async fn read_inbox(
        &self,
        _board: &str,
        _owner: &Principal,
        _key: &str,
        _channel: Option<&str>,
        _limit: usize,
    ) -> Result<Vec<InboxEvent>> {
        anyhow::bail!("sync inbox is unavailable")
    }
}
