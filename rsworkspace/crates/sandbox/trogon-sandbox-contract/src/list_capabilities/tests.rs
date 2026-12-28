use std::time::SystemTime;

use serde_json::json;

use crate::{ProviderKind, ProviderOfferingEntry, WorkerHeartbeat};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn worker(id: &str, kind: &str, terminal: bool) -> Result<WorkerHeartbeat, serde_json::Error> {
    serde_json::from_value(json!({
        "worker_id": id, "provider": kind,
        "capacity": { "max_concurrent_leases": 1, "current_leases": 0 },
        "emitted_at": SystemTime::UNIX_EPOCH,
        "profile": {
            "provider": kind,
            "snapshot": {
                "can_snapshot": false, "can_checkpoint_running": false, "can_restore": false,
                "supported_artifact_types": [], "layered_deltas": false
            },
            "volume": { "supported_modes": [], "supports_s3_backend": false },
            "isolation": {
                "default_tier": "micro_vm", "supported_tiers": ["micro_vm"], "egress_enforcement": "mandatory",
                "supports_terminal": terminal
            },
            "lifecycle": {
                "supports_warm_pool": false, "supports_named_tags": false, "supports_prewarm_per_tenant": false
            },
            "performance": { "cold_start_p50_ms": 0, "cold_restore_p50_ms": 0 },
            "placement": {}
        }
    }))
}

#[test]
fn a_listing_counts_and_merges_the_workers_of_each_provider() -> TestResult {
    let entries = ProviderOfferingEntry::from_live_workers(&[
        worker("a", "firecracker", true)?,
        worker("b", "firecracker", false)?,
        worker("c", "e2b", true)?,
    ]);

    let listed: Vec<_> = entries
        .iter()
        .map(|entry| (entry.provider, entry.live_workers, entry.offering.actions.terminal))
        .collect();
    assert_eq!(
        listed,
        [(ProviderKind::E2b, 1, true), (ProviderKind::Firecracker, 2, false)]
    );
    Ok(())
}
