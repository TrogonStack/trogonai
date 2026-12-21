use std::collections::HashMap;
use std::time::Duration;

use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{CapabilitySupport, Digest, WorkerHeartbeat, WorkerId};
use trogon_sandbox_protocol::DEFAULT_HEARTBEAT_INTERVAL;

use super::{build_heartbeat, run_heartbeat_loop};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn heartbeat_includes_cached_digests_and_warm_pool() -> TestResult {
    let digest = Digest::new(format!("sha256:{}", "a".repeat(64)))?;
    let mut warm_pool_population = HashMap::new();
    warm_pool_population.insert(digest.clone(), 2);
    let worker_id = WorkerId::new("w-1")?;
    let heartbeat = build_heartbeat(
        &worker_id,
        Default::default(),
        4,
        1,
        vec![digest.clone()],
        warm_pool_population.clone(),
        None,
        CapabilitySupport::Supported,
    );
    assert!(heartbeat.profile.snapshot.can_checkpoint_running.is_supported());
    assert!(!crate::PROFILE.snapshot.can_checkpoint_running.is_supported());
    assert_eq!(heartbeat.cached_digests, vec![digest]);
    assert_eq!(heartbeat.warm_pool_population, warm_pool_population);
    assert_eq!(heartbeat.capacity.max_concurrent_leases, 4);
    assert_eq!(heartbeat.capacity.current_leases, 1);
    assert_eq!(heartbeat.worker_id, worker_id);
    assert!(heartbeat.profile.lifecycle.supports_warm_pool.is_supported());
    assert_eq!(heartbeat.profile.lifecycle.max_warm_pool_size, Some(16));
    Ok(())
}

/// The probe passes after the worker starts serving. The heartbeat that follows carries live checkpoint support at
/// once, not on the next interval tick.
#[tokio::test(start_paused = true)]
async fn the_heartbeat_after_the_probe_passes_advertises_live_checkpoint_without_a_tick() -> TestResult {
    let worker_id = WorkerId::new("w-1")?;
    let (probe, live_checkpoint) = watch::channel(false);
    let (published, mut heartbeats) = mpsc::unbounded_channel::<WorkerHeartbeat>();
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        let worker_id = worker_id.clone();
        async move {
            run_heartbeat_loop(live_checkpoint, &cancel, |support| {
                let heartbeat = build_heartbeat(
                    &worker_id,
                    Default::default(),
                    1,
                    0,
                    vec![],
                    HashMap::new(),
                    None,
                    support,
                );
                let published = published.clone();
                async move {
                    let _ = published.send(heartbeat);
                }
            })
            .await;
        }
    });

    let first = heartbeats.recv().await.ok_or("no first heartbeat")?;
    assert!(!first.profile.snapshot.can_checkpoint_running.is_supported());

    let passed_at = tokio::time::Instant::now();
    probe.send_replace(true);
    // The paused clock jumps to the earliest timer once every task is idle, so a heartbeat that waited for the
    // interval would lose to this much shorter bound.
    let after_probe = tokio::time::timeout(DEFAULT_HEARTBEAT_INTERVAL / 10, heartbeats.recv())
        .await
        .map_err(|_| "no heartbeat before the next interval tick after the probe passed")?
        .ok_or("heartbeat loop stopped")?;
    assert!(after_probe.profile.snapshot.can_checkpoint_running.is_supported());
    assert_eq!(
        tokio::time::Instant::now(),
        passed_at,
        "the heartbeat waited on the clock"
    );

    // The interval then counts from that heartbeat, and keeps the advertised value.
    let next = heartbeats.recv().await.ok_or("no interval heartbeat")?;
    assert!(next.profile.snapshot.can_checkpoint_running.is_supported());
    assert!(tokio::time::Instant::now() - passed_at >= DEFAULT_HEARTBEAT_INTERVAL - Duration::from_millis(1));

    cancel.cancel();
    task.await?;
    Ok(())
}
