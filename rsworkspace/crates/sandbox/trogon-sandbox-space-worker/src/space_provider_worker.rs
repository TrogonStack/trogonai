use std::time::SystemTime;

use trogon_sandbox_contract::{ProviderKind, WorkerCapabilities, WorkerCapacity, WorkerHeartbeat};

use crate::SpaceProvider;

impl SpaceProvider {
    /// The heartbeat the worker publishes.
    pub async fn heartbeat(&self) -> WorkerHeartbeat {
        let profile = self.profile();
        WorkerHeartbeat {
            worker_id: self.dispatch_ledger().worker_id().clone(),
            dispatch_protocol: trogon_sandbox_protocol::announced_dispatch_protocol(true),
            native_volume_bindings: Vec::new(),
            provider: ProviderKind::Space,
            capacity: WorkerCapacity {
                max_concurrent_leases: self.config.max_leases.get(),
                current_leases: u32::try_from(self.current_leases().await).unwrap_or(u32::MAX),
                capabilities: WorkerCapabilities::from(&profile),
            },
            emitted_at: SystemTime::now(),
            cached_digests: Vec::new(),
            profile,
            warm_pool_population: Default::default(),
            supports_lease_epoch: Default::default(),
        }
    }
}
