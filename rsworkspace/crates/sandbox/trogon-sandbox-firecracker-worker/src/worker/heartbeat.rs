//! What the worker tells the broker about itself on every heartbeat.

use std::sync::Arc;

use async_nats::Client;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CapabilitySupport, ProviderCapabilityProfile, ProviderKind, WorkerCapabilities, WorkerId,
};
use trogon_sandbox_protocol::spawn_heartbeat_loop;

use super::HEARTBEAT_INTERVAL;
use crate::adapter::FirecrackerProvider;

/// Publishes capacity until `cancel` fires.
///
/// `current_leases` comes from the provider's own map, which recovery has already
/// repopulated, so a restarted worker does not briefly advertise itself as empty and attract
/// every pending lease.
pub fn spawn_heartbeat_task(
    client: Client,
    provider: Arc<FirecrackerProvider>,
    worker_id: WorkerId,
    cancel: CancellationToken,
) {
    spawn_heartbeat_loop(
        client,
        ProviderKind::Firecracker,
        worker_id.clone(),
        HEARTBEAT_INTERVAL,
        cancel,
        move || {
            let (worker_id, provider) = (worker_id.clone(), provider.clone());
            async move {
                provider.sweep_warm_pool().await;
                current_heartbeat(&provider, &worker_id).await
            }
        },
    );
}

/// The heartbeat `provider` publishes now: its configured profile, warm pool and load.
pub(crate) async fn current_heartbeat(
    provider: &FirecrackerProvider,
    worker_id: &WorkerId,
) -> trogon_sandbox_contract::WorkerHeartbeat {
    let mut profile = provider.profile();
    let warm = &provider.config().warm_pool;
    let warm_enabled = warm.max_snapshots > 0 && warm.max_bytes > 0;
    profile.lifecycle.supports_warm_pool = CapabilitySupport::from(warm_enabled);
    profile.lifecycle.max_warm_pool_size = warm_enabled.then(|| u32::try_from(warm.max_snapshots).unwrap_or(u32::MAX));
    build_heartbeat(
        worker_id,
        provider.config().max_concurrent_leases,
        provider.current_lease_count().await,
        profile,
        provider.cached_digests().await,
    )
}

pub(crate) fn build_heartbeat(
    worker_id: &WorkerId,
    max_concurrent_leases: u32,
    current_leases: u32,
    profile: ProviderCapabilityProfile,
    cached_digests: Vec<trogon_sandbox_contract::Digest>,
) -> trogon_sandbox_contract::WorkerHeartbeat {
    trogon_sandbox_contract::WorkerHeartbeat {
        supports_lease_epoch: CapabilitySupport::Unsupported,
        worker_id: worker_id.clone(),
        provider: ProviderKind::Firecracker,
        capacity: trogon_sandbox_contract::WorkerCapacity {
            max_concurrent_leases,
            current_leases,
            capabilities: WorkerCapabilities::from(&profile),
        },
        emitted_at: std::time::SystemTime::now(),
        cached_digests,
        profile,
        warm_pool_population: std::collections::HashMap::new(),
        dispatch_protocol: trogon_sandbox_protocol::announced_dispatch_protocol(true),
        native_volume_bindings: Default::default(),
    }
}
