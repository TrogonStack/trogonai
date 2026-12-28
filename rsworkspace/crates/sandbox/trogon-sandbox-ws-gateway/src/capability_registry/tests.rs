use std::time::{Duration, SystemTime};

use serde_json::json;
use trogon_sandbox_contract::{ProviderKind, WorkerHeartbeat};

use super::CapabilityRegistry;
use crate::ProviderCapabilityEntry;
use crate::constants::HEARTBEAT_FRESHNESS;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn heartbeat(worker: &str, terminal: bool, emitted_at: SystemTime) -> Result<WorkerHeartbeat, serde_json::Error> {
    serde_json::from_value(json!({
        "worker_id": worker,
        "provider": "firecracker",
        "capacity": { "max_concurrent_leases": 1, "current_leases": 0 },
        "emitted_at": emitted_at,
        "profile": {
            "provider": "firecracker",
            "snapshot": {
                "can_snapshot": false, "can_checkpoint_running": false, "can_restore": false,
                "supported_artifact_types": [], "layered_deltas": false
            },
            "volume": { "supported_modes": [], "supports_s3_backend": false },
            "isolation": {
                "default_tier": "micro_vm", "supported_tiers": ["micro_vm"], "egress_enforcement": "none",
                "supports_terminal": terminal
            },
            "lifecycle": {
                "supports_warm_pool": false, "supports_named_tags": false, "supports_prewarm_per_tenant": false
            },
            "performance": { "cold_start_p50_ms": 0, "cold_restore_p50_ms": 0 }
        }
    }))
}

async fn firecracker(registry: &CapabilityRegistry) -> Option<ProviderCapabilityEntry> {
    registry
        .snapshot()
        .await
        .providers
        .into_iter()
        .find(|entry| entry.kind == ProviderKind::Firecracker)
}

#[tokio::test]
async fn workers_of_one_provider_are_counted_and_merged_by_id() -> TestResult {
    let registry = CapabilityRegistry::new();
    let now = SystemTime::now();
    for worker in [("a", true), ("b", false), ("a", true)] {
        registry.record_heartbeat(heartbeat(worker.0, worker.1, now)?).await;
    }

    let entry = firecracker(&registry).await.ok_or("no entry")?;
    assert_eq!(entry.live_workers, 2);
    assert!(!entry.offering.ok_or("no offering")?.actions.terminal);
    Ok(())
}

#[tokio::test]
async fn a_stale_worker_stops_counting_and_is_dropped() -> TestResult {
    let registry = CapabilityRegistry::new();
    let now = SystemTime::now();
    let stale = now - HEARTBEAT_FRESHNESS - Duration::from_secs(1);
    let far_ahead = now + HEARTBEAT_FRESHNESS * 2;
    registry.record_heartbeat(heartbeat("stale", false, stale)?).await;
    registry.record_heartbeat(heartbeat("ahead", false, far_ahead)?).await;

    let entry = firecracker(&registry).await.ok_or("no entry")?;
    assert_eq!(entry.live_workers, 0);
    assert_eq!(entry.offering, None);
    assert!(registry.live.read().await.is_empty());
    Ok(())
}
