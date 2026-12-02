use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::Instant;

use crate::nats_host_control::is_subject_token;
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
mod tests {
    use super::*;

    fn heartbeat(id: &str, group: &str) -> HostHeartbeat {
        HostHeartbeat {
            id: id.to_string(),
            labels: [("hostgroup".to_string(), group.to_string())].into(),
            ..HostHeartbeat::default()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn ignores_ids_that_cannot_be_subject_tokens() {
        let roster = HostRoster::new("g", Duration::from_secs(30));
        for id in ["a.b", "*", "a b", ">"] {
            roster.record(&heartbeat(id, "g"));
        }
        assert_eq!(roster.pick().await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn picks_a_host_of_the_group_and_ignores_others() {
        let roster = HostRoster::new("g", Duration::from_secs(30));
        roster.record(&heartbeat("other", "x"));
        roster.record(&heartbeat("mine", "g"));
        assert_eq!(roster.pick().await.as_deref(), Some("mine"));
    }

    #[tokio::test(start_paused = true)]
    async fn prefers_the_most_recent_beat() {
        let roster = HostRoster::new("g", Duration::from_secs(30));
        roster.record(&heartbeat("a", "g"));
        tokio::time::advance(Duration::from_secs(5)).await;
        roster.record(&heartbeat("b", "g"));
        assert_eq!(roster.pick().await.as_deref(), Some("b"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stale_host_is_not_picked_and_the_wait_gives_up() {
        let roster = HostRoster::new("g", Duration::from_secs(30));
        roster.record(&heartbeat("a", "g"));
        tokio::time::advance(Duration::from_secs(31)).await;
        assert_eq!(roster.pick().await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_the_first_beat() {
        let roster = std::sync::Arc::new(HostRoster::new("g", Duration::from_secs(30)));
        let late = std::sync::Arc::clone(&roster);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            late.record(&heartbeat("a", "g"));
        });
        assert_eq!(roster.pick().await.as_deref(), Some("a"));
    }
}
