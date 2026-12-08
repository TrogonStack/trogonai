use anyhow::{Result, ensure};
use board_domain::board::Principal;
use board_domain::pull_watcher::{PullWatcherAction, PullWatcherCommand, PullWatcherDecideError};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    PullWatcherError, PullWatchers, WatchSnapshot,
    constants::{INBOX_BATCH_MAX, INBOX_HISTORY_MAX},
    lease_tokens,
};

mod inbox_ack;
mod inbox_error;
mod inbox_push;
pub use board_domain::pull_watcher::InboxEvent;
pub use inbox_ack::InboxAck;
pub use inbox_error::InboxError;
use inbox_push::InboxPush;

pub struct InboxPushInput {
    pub platform_id: String,
    pub channel: String,
    pub thread: String,
    pub event: Value,
    pub raw_json: Option<String>,
}

pub struct InboxMatch {
    pub event: InboxEvent,
    pub lease: String,
    pub attempt: u8,
}

pub struct InboxLease<'a> {
    pub id: &'a str,
    pub lease: &'a str,
}

#[derive(Clone, Copy)]
pub enum InboxDisposition {
    Complete,
    Retry,
}

impl WatchSnapshot {
    pub fn inbox_history<'a>(
        &'a self,
        key: &'a str,
        channel: Option<&'a str>,
    ) -> Result<impl Iterator<Item = &'a InboxEvent> + 'a> {
        self.require_inbox(key)?;
        Ok(self
            .state
            .inbox_history()
            .iter()
            .rev()
            .filter(move |event| event.key == key && channel.is_none_or(|channel| event.channel == channel)))
    }

    pub fn inbox_event(&self, key: &str, id: &str) -> Option<&InboxEvent> {
        self.state.inbox_event(key, id)
    }

    pub fn inbox_claimable(&self, key: &str, now: u64) -> Vec<InboxEvent> {
        self.state
            .inbox_heads(key, now)
            .into_iter()
            .map(|item| item.event.clone())
            .collect()
    }

    fn require_inbox(&self, key: &str) -> Result<()> {
        ensure!(self.state.has_inbox(key), PullWatcherError::NoRegistration);
        Ok(())
    }
}

impl PullWatchers {
    pub async fn verify_inbox_lease(
        &self,
        board: &str,
        owner: &Principal,
        key: &str,
        proof: InboxLease<'_>,
        now: u64,
    ) -> Result<InboxEvent> {
        let snapshot = self.snapshot(board, owner).await?;
        snapshot.require_inbox(key)?;
        let item = snapshot
            .state
            .inbox_pending(key, proof.id)
            .ok_or(PullWatcherError::NoMatch)?;
        ensure!(
            item.lease
                .as_ref()
                .is_some_and(|lease| lease.key == proof.lease && lease.until_ms > now),
            PullWatcherError::StaleLease
        );
        Ok(item.event.clone())
    }

    pub async fn push_inbox(
        &self,
        board: &str,
        owner: &Principal,
        key: &str,
        events: Vec<InboxPushInput>,
        now: u64,
    ) -> Result<()> {
        ensure!((1..=INBOX_BATCH_MAX).contains(&events.len()), InboxError::BatchSize);
        let subject = Self::subject(board, owner)?;
        let events = events
            .into_iter()
            .map(|input| {
                let input = InboxPush::new(key, input)?.into_input();
                let hash = Sha256::digest(serde_json::to_vec(&(subject.as_str(), key, &input.platform_id))?);
                Ok(InboxEvent {
                    id: hex::encode(&hash[..16]),
                    key: key.into(),
                    channel: input.channel,
                    thread: input.thread,
                    event: input.event,
                    raw_json: input.raw_json,
                    received_at_ms: now,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let command = PullWatcherCommand {
            subject: subject.as_str().to_owned(),
            action: PullWatcherAction::PushInbox {
                key: key.to_owned(),
                events,
            },
        };
        match self.commit(&command).await? {
            Ok(_) | Err(PullWatcherDecideError::NoChanges) => Ok(()),
            Err(error) => Err(PullWatcherError::from_decision(error)),
        }
    }

    pub async fn pull_inbox(
        &self,
        board: &str,
        owner: &Principal,
        key: &str,
        limit: usize,
        now: u64,
    ) -> Result<Vec<InboxMatch>> {
        let snapshot = self.snapshot(board, owner).await?;
        let visible: Vec<_> = snapshot
            .inbox_claimable(key, now)
            .into_iter()
            .map(|event| event.id)
            .collect();
        self.pull_inbox_visible(board, owner, key, limit, now, &visible).await
    }

    pub async fn pull_inbox_visible(
        &self,
        board: &str,
        owner: &Principal,
        key: &str,
        limit: usize,
        now: u64,
        visible: &[String],
    ) -> Result<Vec<InboxMatch>> {
        ensure!((1..=INBOX_BATCH_MAX).contains(&limit), InboxError::Limit);
        let tokens = lease_tokens(limit.min(visible.len())).map_err(InboxError::Entropy)?;
        let command = PullWatcherCommand {
            subject: Self::subject(board, owner)?.as_str().to_owned(),
            action: PullWatcherAction::PullInbox {
                key: key.to_owned(),
                limit,
                now,
                visible: visible.to_vec(),
                tokens: tokens.clone(),
            },
        };
        match self.commit(&command).await? {
            Ok(state) => Ok(tokens
                .into_iter()
                .filter_map(|token| {
                    state.leased_inbox(&token).map(|item| InboxMatch {
                        event: item.event.clone(),
                        attempt: item.attempts,
                        lease: token,
                    })
                })
                .collect()),
            Err(PullWatcherDecideError::NoChanges) => Ok(Vec::new()),
            Err(error) => Err(PullWatcherError::from_decision(error)),
        }
    }

    pub async fn ack_inbox(
        &self,
        board: &str,
        owner: &Principal,
        key: &str,
        ack: InboxAck<'_>,
        now: u64,
    ) -> Result<()> {
        let command = PullWatcherCommand {
            subject: Self::subject(board, owner)?.as_str().to_owned(),
            action: PullWatcherAction::AckInbox {
                key: key.to_owned(),
                id: ack.id.to_owned(),
                lease: ack.lease.to_owned(),
                retry: matches!(ack.disposition, InboxDisposition::Retry),
                now,
            },
        };
        self.commit(&command)
            .await?
            .map(drop)
            .map_err(PullWatcherError::from_decision)
    }

    pub async fn read_inbox(
        &self,
        board: &str,
        owner: &Principal,
        key: &str,
        channel: Option<&str>,
        limit: usize,
    ) -> Result<Vec<InboxEvent>> {
        ensure!((1..=INBOX_HISTORY_MAX).contains(&limit), InboxError::HistoryLimit);
        let snapshot = self.snapshot(board, owner).await?;
        Ok(snapshot.inbox_history(key, channel)?.take(limit).cloned().collect())
    }
}
