use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::subject_token::is_subject_token;
use crate::washlet::HostHeartbeat;

/// The washlets of one host group that have sent a heartbeat lately.
pub(crate) struct HostRoster {
    group: String,
    freshness: Duration,
    seen: Mutex<HashMap<String, (Instant, Option<String>)>>,
    beat: Notify,
}

impl HostRoster {
    pub(crate) fn new(group: impl Into<String>, freshness: Duration) -> Self {
        Self {
            group: group.into(),
            freshness,
            seen: Mutex::default(),
            beat: Notify::new(),
        }
    }

    pub(crate) fn group(&self) -> &str {
        &self.group
    }

    pub(crate) fn freshness(&self) -> Duration {
        self.freshness
    }

    /// Notes a heartbeat. One from another group is not ours to place on.
    pub(crate) fn record(&self, heartbeat: &HostHeartbeat) {
        if (!self.group.is_empty() && heartbeat.host_group() != Some(self.group.as_str()))
            || !is_subject_token(&heartbeat.id)
        {
            return;
        }
        if let Ok(mut seen) = self.seen.lock() {
            let started = (!heartbeat.started_at.is_empty()).then(|| heartbeat.started_at.clone());
            seen.insert(heartbeat.id.clone(), (Instant::now(), started));
        }
        self.beat.notify_waiters();
    }

    /// The host heard from most recently, if any beat inside the freshness window.
    fn freshest(&self) -> Option<String> {
        let seen = self.seen.lock().ok()?;
        seen.iter()
            .filter(|(_, (at, _))| at.elapsed() <= self.freshness)
            .max_by_key(|(_, (at, _))| *at)
            .map(|(id, _)| id.clone())
    }

    pub(crate) fn fresh_hosts(&self) -> Vec<String> {
        self.seen.lock().map_or_else(
            |_| Vec::new(),
            |seen| {
                seen.iter()
                    .filter(|(_, (at, _))| at.elapsed() <= self.freshness)
                    .map(|(host, _)| host.clone())
                    .collect()
            },
        )
    }

    pub(crate) fn started_at(&self, host: &str) -> Option<String> {
        let seen = self.seen.lock().ok()?;
        let (at, started) = seen.get(host)?;
        (at.elapsed() <= self.freshness).then(|| started.clone()).flatten()
    }

    /// A fresh host, waiting up to the freshness window for one to beat.
    pub(crate) async fn pick(&self) -> Option<String> {
        let deadline = Instant::now() + self.freshness;
        loop {
            let notified = self.beat.notified();
            if let Some(id) = self.freshest() {
                return Some(id);
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests;
