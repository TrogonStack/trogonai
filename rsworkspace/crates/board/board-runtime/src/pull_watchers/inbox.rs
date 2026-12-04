use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use board_domain::board::Principal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{
    Entry, Lease, PullWatcherError, PullWatchers, WatchSnapshot,
    constants::{INBOX_BATCH_MAX, INBOX_HISTORY_MAX, LEASE_MS, MAX_TRIES, RETRIES},
};

mod inbox_ack;
mod inbox_error;
mod inbox_push;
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

pub struct InboxLease<'a> {
    pub id: &'a str,
    pub lease: &'a str,
}

#[derive(Clone, Copy)]
pub enum InboxDisposition {
    Complete,
    Retry,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct PendingInbox {
    event: InboxEvent,
    position: usize,
    attempts: u8,
    lease: Option<Lease>,
    retry_at_ms: Option<u64>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) enum InboxChange {
    Set(Box<PendingInbox>),
    Remove(String),
}

#[derive(Clone, Default)]
pub(super) struct InboxState {
    history: Vec<InboxEvent>,
    pending: BTreeMap<String, PendingInbox>,
}

impl InboxState {
    pub(super) fn receive(&mut self, events: Vec<InboxEvent>) {
        for event in events {
            if self.history.iter().any(|previous| previous.id == event.id) {
                continue;
            }
            self.pending.insert(
                event.id.clone(),
                PendingInbox {
                    event: event.clone(),
                    position: self.history.len(),
                    attempts: 0,
                    lease: None,
                    retry_at_ms: None,
                },
            );
            self.history.push(event);
        }
    }

    pub(super) fn change(&mut self, changes: Vec<InboxChange>) {
        for change in changes {
            match change {
                InboxChange::Set(item) => {
                    self.pending.insert(item.event.id.clone(), *item);
                }
                InboxChange::Remove(id) => {
                    self.pending.remove(&id);
                }
            }
        }
    }

    fn heads(&self, key: &str, now: u64) -> Vec<&PendingInbox> {
        let mut pending: Vec<_> = self.pending.values().filter(|item| item.event.key == key).collect();
        pending.sort_unstable_by_key(|item| item.position);
        let mut threads = BTreeSet::new();
        pending
            .into_iter()
            .filter(|item| {
                threads.insert(item.event.thread.as_str())
                    && item.lease.as_ref().is_none_or(|lease| lease.until_ms <= now)
                    && item.retry_at_ms.is_none_or(|retry| retry <= now)
            })
            .collect()
    }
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
            .inbox
            .history
            .iter()
            .rev()
            .filter(move |event| event.key == key && channel.is_none_or(|channel| event.channel == channel)))
    }

    pub fn inbox_event(&self, key: &str, id: &str) -> Option<&InboxEvent> {
        self.state
            .inbox
            .history
            .iter()
            .find(|event| event.key == key && event.id == id)
    }

    pub fn inbox_claimable(&self, key: &str, now: u64) -> Vec<InboxEvent> {
        self.state
            .inbox
            .heads(key, now)
            .into_iter()
            .map(|item| item.event.clone())
            .collect()
    }

    fn require_inbox(&self, key: &str) -> Result<()> {
        ensure!(
            self.registration()
                .is_some_and(|registration| registration.sync().iter().any(|entry| entry.key == key)),
            PullWatcherError::NoRegistration
        );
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
            .inbox
            .pending
            .get(proof.id)
            .filter(|item| item.event.key == key)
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
        let events = events
            .into_iter()
            .map(|input| InboxPush::new(key, input))
            .collect::<Result<Vec<_>, _>>()?;
        for _ in 0..RETRIES {
            let snapshot = self.snapshot(board, owner).await?;
            snapshot.require_inbox(key)?;
            let mut received = Vec::new();
            let mut seen = BTreeSet::new();
            for event in &events {
                let input = event.input();
                let hash = Sha256::digest(serde_json::to_vec(&(
                    snapshot.subject.as_str(),
                    key,
                    &input.platform_id,
                ))?);
                let id = hex::encode(&hash[..16]);
                if snapshot.inbox_event(key, &id).is_some() || !seen.insert(id.clone()) {
                    continue;
                }
                received.push(InboxEvent {
                    id,
                    key: key.into(),
                    channel: input.channel.clone(),
                    thread: input.thread.clone(),
                    event: input.event.clone(),
                    raw_json: input.raw_json.clone(),
                    received_at_ms: now,
                });
            }
            if received.is_empty() || self.append(&snapshot, Entry::InboxReceived(received)).await? {
                return Ok(());
            }
        }
        Err(PullWatcherError::Contended.into())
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
        for _ in 0..RETRIES {
            let snapshot = self.snapshot(board, owner).await?;
            snapshot.require_inbox(key)?;
            let mut changes = Vec::new();
            let mut leased = Vec::new();
            for head in snapshot
                .state
                .inbox
                .heads(key, now)
                .into_iter()
                .filter(|item| visible.contains(&item.event.id))
                .take(limit)
            {
                let attempt = head.attempts + u8::from(head.lease.is_some());
                if attempt >= MAX_TRIES {
                    changes.push(InboxChange::Remove(head.event.id.clone()));
                    continue;
                }
                let mut entropy = [0u8; 16];
                getrandom::fill(&mut entropy).map_err(InboxError::Entropy)?;
                let token = hex::encode(entropy);
                leased.push(InboxMatch {
                    event: head.event.clone(),
                    lease: token.clone(),
                    attempt,
                });
                changes.push(InboxChange::Set(Box::new(PendingInbox {
                    lease: Some(Lease {
                        key: token,
                        until_ms: now.saturating_add(LEASE_MS),
                    }),
                    attempts: attempt,
                    retry_at_ms: None,
                    ..head.clone()
                })));
            }
            if changes.is_empty() || self.append(&snapshot, Entry::InboxChanged(changes)).await? {
                return Ok(leased);
            }
        }
        Err(PullWatcherError::Contended.into())
    }

    pub async fn ack_inbox(
        &self,
        board: &str,
        owner: &Principal,
        key: &str,
        ack: InboxAck<'_>,
        now: u64,
    ) -> Result<()> {
        for _ in 0..RETRIES {
            let snapshot = self.snapshot(board, owner).await?;
            snapshot.require_inbox(key)?;
            let item = snapshot
                .state
                .inbox
                .pending
                .get(ack.id)
                .filter(|item| item.event.key == key)
                .ok_or(PullWatcherError::NoMatch)?;
            ensure!(
                item.lease.as_ref().is_some_and(|lease| lease.key == ack.lease),
                PullWatcherError::StaleLease
            );
            let attempts = item.attempts + 1;
            let change = if matches!(ack.disposition, InboxDisposition::Retry) && attempts < MAX_TRIES {
                let delay = (1_000u64 << (attempts - 1)).min(30_000);
                InboxChange::Set(Box::new(PendingInbox {
                    attempts,
                    lease: None,
                    retry_at_ms: Some(now.saturating_add(delay)),
                    ..item.clone()
                }))
            } else {
                InboxChange::Remove(ack.id.into())
            };
            if self.append(&snapshot, Entry::InboxChanged(vec![change])).await? {
                return Ok(());
            }
        }
        Err(PullWatcherError::Contended.into())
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
