//! Keeps the process-wide [`ServerClock`] in step with NATS without waiting for
//! requests to arrive.

use std::sync::OnceLock;
use std::time::Duration;

use async_nats::jetstream::kv::Store;
use tokio::sync::watch;

use crate::clock::{
    Authority, ClockFailure, ClockProbe, ServerClock, PROBE_INTERVAL, PROBE_TIMEOUT,
};
use crate::constants::CLOCK_KEY_PREFIX;

const SWEEP_TIMEOUT: Duration = Duration::from_secs(5);
const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("state stream leader unavailable or changed during probe")]
    LeadershipChanged,
    #[error("kv put: {0}")]
    Put(String),
    #[error("kv read back: {0}")]
    Read(String),
    #[error("probe entry missing at revision {0}")]
    Missing(u64),
    #[error("machine slept during the probe")]
    Slept,
}

/// The reserved KV key this process probes with.
pub fn clock_key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| format!("{CLOCK_KEY_PREFIX}{:016x}", rand::random::<u64>()))
}

async fn authority(kv: &Store, clock: &ServerClock) -> Result<Authority, ProbeError> {
    let info = kv
        .stream
        .get_info()
        .await
        .map_err(|e| ProbeError::Read(e.to_string()))?;
    let leader = match info.cluster {
        None => None,
        Some(cluster) => match cluster.leader.filter(|leader| !leader.is_empty()) {
            Some(leader) => Some(leader),
            None => {
                clock.observe_authority(None);
                return Err(ProbeError::LeadershipChanged);
            }
        },
    };
    let authority = Authority {
        stream_created_nanos: info.created.unix_timestamp_nanos(),
        leader,
    };
    clock.observe_authority(Some(authority.clone()));
    Ok(authority)
}

/// Writes this process's clock key and reads back the time the server stamped on
/// that revision.
pub async fn probe(kv: &Store, clock: &ServerClock) -> Result<ClockProbe, ProbeError> {
    let before = authority(kv, clock).await?;
    let key = clock_key();
    let wakes = clock.wake_count();
    let sent = clock.monotonic_now();
    let revision = kv
        .put(key, bytes::Bytes::from_static(b"1"))
        .await
        .map_err(|e| ProbeError::Put(e.to_string()))?;
    let entry = kv
        .entry_for_revision(key, revision)
        .await
        .map_err(|e| ProbeError::Read(e.to_string()))?
        .ok_or(ProbeError::Missing(revision))?;
    let received = clock.monotonic_now();
    let subject = format!("{}{key}", kv.prefix);
    if let Err(e) = kv.stream.purge().filter(subject).await {
        tracing::debug!(err = %e, "clock probe purge");
    }
    if authority(kv, clock).await? != before {
        return Err(ProbeError::LeadershipChanged);
    }
    if clock.wake_count() != wakes {
        return Err(ProbeError::Slept);
    }
    Ok(ClockProbe {
        sent,
        received,
        server_millis: (entry.created.unix_timestamp_nanos() / 1_000_000) as i64,
    })
}

/// Removes every message under the reserved clock prefix, including purge
/// markers that earlier releases left behind for each process's probe key. A
/// peer probing at the same moment loses that one sample and keeps its last
/// estimate.
pub async fn sweep(kv: &Store) {
    let subject = format!("{}{CLOCK_KEY_PREFIX}>", kv.prefix);
    match tokio::time::timeout(SWEEP_TIMEOUT, kv.stream.purge().filter(subject)).await {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::debug!(err = %e, "clock key sweep"),
        Err(_) => tracing::debug!("clock key sweep timed out"),
    }
}

async fn probe_into(kv: &Store, clock: &ServerClock, timeout: Duration) {
    let started = clock.wake_count();
    match tokio::time::timeout(timeout, probe(kv, clock)).await {
        Ok(Ok(sample)) => clock.install_probe(sample, started),
        Ok(Err(error)) => {
            let failure = match error {
                ProbeError::LeadershipChanged => ClockFailure::LeadershipChanged,
                ProbeError::Slept => ClockFailure::Suspended,
                _ => ClockFailure::ProbeFailed,
            };
            clock.probe_failed(failure);
            tracing::warn!(%error, "clock probe failed");
        }
        Err(_) => clock.probe_failed(ClockFailure::ProbeTimedOut),
    }
    let health = clock.deadline_diagnostics();
    if health.failure_cause.is_some() {
        tracing::warn!(?health, "workflow clock degraded or unavailable");
    } else {
        tracing::debug!(?health, "workflow clock synchronized");
    }
}

/// Both transports share one probe loop. Repeat failed startup or leader
/// probes promptly, without a busy loop while the stream has no leader.
pub async fn start(kv: Store, clock: ServerClock, mut ctx: watch::Receiver<bool>) {
    let Some(guard) = clock.begin_sync() else {
        return;
    };
    sweep(&kv).await;
    probe_into(&kv, &clock, STARTUP_TIMEOUT).await;
    tokio::spawn(async move {
        let _guard = guard;
        loop {
            let delay = if clock.deadline_now().is_some() {
                PROBE_INTERVAL
            } else {
                Duration::from_secs(1)
            };
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = clock.resync_requested() => {}
                changed = ctx.changed() => {
                    if changed.is_err() || !*ctx.borrow() {
                        return;
                    }
                    continue;
                }
            }
            probe_into(&kv, &clock, PROBE_TIMEOUT).await;
        }
    });
}
