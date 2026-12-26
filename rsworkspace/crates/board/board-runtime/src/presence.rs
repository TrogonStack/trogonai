//! Which agents asked for work moments ago and found none.
//!
//! This is a hint, not a record: entries live in a bucket that forgets them, nothing replays them,
//! and no decision depends on them.

mod constants;
mod signal;

use std::cmp::Reverse;
use std::collections::BTreeMap;

use anyhow::Result;
use async_nats::jetstream::kv;
use board_domain::{board::ChannelPath, thread::ActorProfile};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use trogon_decider_nats::ensure_bucket;

use crate::{Store, board_id, lookup_index::dimension};
use constants::{AVAILABLE_FOR, BUCKET};
pub(crate) use signal::PresenceSignal;

/// What a claim call asked for.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkRequest<'a> {
    pub(crate) actor: &'a str,
    pub(crate) channel: &'a str,
    pub(crate) labels: &'a BTreeMap<String, String>,
}

/// An agent that asked for work in a channel and found none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AvailableAgent {
    pub actor: String,
    pub name: Option<String>,
    pub avatar: Option<String>,
    pub is_workload: bool,
    pub channel: String,
    pub labels: BTreeMap<String, String>,
    pub seen_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    actor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    avatar: Option<String>,
    is_workload: bool,
    channel: String,
    labels: BTreeMap<String, String>,
    seen_at_ms: u64,
    /// Whether the claim call that wrote this is still open.
    waiting: bool,
}

impl Entry {
    fn new(request: WorkRequest<'_>, profile: Option<ActorProfile>, is_workload: bool, seen_at_ms: u64) -> Self {
        let (name, avatar) = profile.map_or((None, None), |profile| {
            (Some(profile.name).filter(|name| !name.is_empty()), profile.avatar)
        });
        Self {
            actor: request.actor.to_owned(),
            name,
            avatar,
            is_workload,
            channel: request.channel.to_owned(),
            labels: request.labels.clone(),
            seen_at_ms,
            waiting: true,
        }
    }

    fn is_available_at(&self, now_ms: u64) -> bool {
        u128::from(now_ms.saturating_sub(self.seen_at_ms)) < AVAILABLE_FOR.as_millis()
    }
}

/// The key of one claim call. Calls that ask for the same work share everything but the last part.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    request: String,
    claim: String,
}

impl Key {
    fn new(board: &str, request: WorkRequest<'_>, claim: &str) -> Result<Self> {
        let asked = serde_json::to_string(&(request.actor, request.channel, request.labels))?;
        Ok(Self {
            request: format!("v1.{board}.{}", dimension(&asked)),
            claim: claim.to_owned(),
        })
    }

    fn sibling(&self, claim: &str) -> Self {
        Self {
            request: self.request.clone(),
            claim: claim.to_owned(),
        }
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.request, self.claim)
    }
}

/// The last parts of the keys under `prefix`, deleted ones included. Entries vanish while a consumer
/// over them is being read, so this asks the stream for its subjects instead of counting messages.
async fn keys_under(bucket: &kv::Store, prefix: &str) -> Result<Vec<String>> {
    let prefix = format!("{}{prefix}.", bucket.prefix);
    let mut subjects = bucket.stream.info_with_subjects(format!("{prefix}>")).await?;
    let mut keys = Vec::new();
    while let Some(subject) = subjects.next().await {
        let (subject, _) = subject?;
        keys.extend(subject.strip_prefix(&prefix).map(str::to_owned));
    }
    Ok(keys)
}

/// The entry at `key` with its revision, if it is there and this build can read it.
async fn entry(bucket: &kv::Store, key: &str) -> Result<Option<(u64, Entry)>> {
    let Some(found) = bucket.entry(key).await? else {
        return Ok(None);
    };
    if found.operation != kv::Operation::Put {
        return Ok(None);
    }
    match serde_json::from_slice(&found.value) {
        Ok(entry) => Ok(Some((found.revision, entry))),
        Err(error) => {
            tracing::warn!(key, %error, "ignoring an unreadable agent presence entry");
            Ok(None)
        }
    }
}

impl Store {
    async fn presence_bucket(&self) -> Result<&kv::Store> {
        self.presence
            .get_or_try_init(|| async {
                Ok(ensure_bucket(
                    &self.js,
                    kv::Config {
                        bucket: BUCKET.into(),
                        history: 1,
                        max_age: AVAILABLE_FOR,
                        ..Default::default()
                    },
                )
                .await?)
            })
            .await
    }

    /// Agents that asked `board` for work shortly before `now_ms` and found none, newest first, once
    /// per actor and channel. Only channels that `readable` accepts are covered; an agent can wait in
    /// one that holds nothing yet, so the board's channel list is not enough to go by.
    pub async fn available_agents(
        &self,
        board: &str,
        readable: impl Fn(&ChannelPath) -> bool,
        now_ms: u64,
    ) -> Result<Vec<AvailableAgent>> {
        board_id(board)?;
        let bucket = self.presence_bucket().await?;
        let prefix = format!("v1.{board}");
        let mut latest = BTreeMap::<(String, String), Entry>::new();
        for key in keys_under(bucket, &prefix).await? {
            let Some((_, entry)) = entry(bucket, &format!("{prefix}.{key}")).await? else {
                continue;
            };
            if !entry.is_available_at(now_ms) || !entry.channel.parse().is_ok_and(|channel| readable(&channel)) {
                continue;
            }
            let slot = (entry.actor.clone(), entry.channel.clone());
            if latest.get(&slot).is_none_or(|seen| seen.seen_at_ms < entry.seen_at_ms) {
                latest.insert(slot, entry);
            }
        }
        let mut agents: Vec<_> = latest
            .into_values()
            .map(|entry| AvailableAgent {
                actor: entry.actor,
                name: entry.name,
                avatar: entry.avatar,
                is_workload: entry.is_workload,
                channel: entry.channel,
                labels: entry.labels,
                seen_at_ms: entry.seen_at_ms,
            })
            .collect();
        agents.sort_by(|a, b| {
            (Reverse(a.seen_at_ms), &a.actor, &a.channel).cmp(&(Reverse(b.seen_at_ms), &b.actor, &b.channel))
        });
        Ok(agents)
    }
}

#[cfg(all(test, feature = "test-support"))]
mod tests;
