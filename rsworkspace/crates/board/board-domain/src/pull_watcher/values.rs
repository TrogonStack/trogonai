use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::board::Principal;

pub type WatchDefinitions = BTreeMap<String, String>;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyncRegistration {
    pub key: String,
    pub platform: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct VercelWakeTarget {
    pub team_id: String,
    pub project_id: String,
    pub environment: String,
    pub path: String,
    pub branch: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Registration {
    pub(super) owner: Principal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) workflow_repository_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) wake: Option<VercelWakeTarget>,
    pub(super) activation: u64,
    pub watch: WatchDefinitions,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) sync: Vec<SyncRegistration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sync_activation: Option<u64>,
    pub hash: String,
}

impl Registration {
    pub fn owner(&self) -> &Principal {
        &self.owner
    }

    pub fn wake(&self) -> Option<&VercelWakeTarget> {
        self.wake.as_ref()
    }

    pub fn workflow_repository_id(&self) -> Option<&str> {
        self.workflow_repository_id.as_deref()
    }

    pub fn sync(&self) -> &[SyncRegistration] {
        &self.sync
    }

    pub fn accepts_sync(&self, key: &str, position: u64) -> bool {
        self.sync_activation.is_some_and(|activation| activation < position)
            && self.sync.iter().any(|entry| entry.key == key)
    }

    pub fn owner_id(&self) -> String {
        match &self.owner {
            Principal::Person(id) | Principal::Workload(id) => id.clone().into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MatchSource {
    pub position: u64,
    pub watcher: String,
    pub thread: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Lease {
    pub key: String,
    pub until_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Pending {
    pub id: String,
    pub source: MatchSource,
    pub attempts: u8,
    pub lease: Option<Lease>,
    pub retry_at_ms: Option<u64>,
}

impl Pending {
    pub fn ready(&self, now: u64) -> bool {
        self.lease.as_ref().is_none_or(|lease| lease.until_ms <= now)
            && self.retry_at_ms.is_none_or(|retry| retry <= now)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct InboxEvent {
    pub id: String,
    pub key: String,
    pub channel: String,
    pub thread: String,
    pub event: Value,
    pub raw_json: Option<String>,
    pub received_at_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct PendingInbox {
    pub event: InboxEvent,
    pub position: usize,
    pub attempts: u8,
    pub lease: Option<Lease>,
    pub retry_at_ms: Option<u64>,
}

impl PendingInbox {
    pub fn ready(&self, now: u64) -> bool {
        self.lease.as_ref().is_none_or(|lease| lease.until_ms <= now)
            && self.retry_at_ms.is_none_or(|retry| retry <= now)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum MatchChange {
    Set(Pending),
    Remove(String),
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub enum InboxChange {
    Set(Box<PendingInbox>),
    Remove(String),
}
