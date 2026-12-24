use std::sync::Arc;
use std::time::SystemTime;

use async_nats::Client;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CapabilitySupport, ProviderCapabilityProfile, ProviderKind, WorkerCapabilities, WorkerCapacity, WorkerHeartbeat,
    WorkerId,
};
use trogon_sandbox_protocol::{DEFAULT_HEARTBEAT_INTERVAL, spawn_heartbeat_loop};

pub fn build_heartbeat(
    worker_id: &WorkerId,
    max_concurrent_leases: u32,
    current_leases: u32,
    profile: &ProviderCapabilityProfile,
) -> WorkerHeartbeat {
    WorkerHeartbeat {
        supports_lease_epoch: CapabilitySupport::Unsupported,
        worker_id: worker_id.clone(),
        provider: ProviderKind::Subprocess,
        capacity: WorkerCapacity {
            max_concurrent_leases,
            current_leases,
            capabilities: WorkerCapabilities::from(profile),
        },
        emitted_at: SystemTime::now(),
        cached_digests: Vec::new(),
        profile: profile.clone(),
        warm_pool_population: Default::default(),
        dispatch_protocol: Default::default(),
        native_volume_bindings: Default::default(),
    }
}

/// Tells the broker this worker exists and which capabilities it advertises. The handle finishes once `cancel` has
/// fired and the heartbeat has stopped.
pub fn spawn_heartbeat_task(
    client: Client,
    worker_id: WorkerId,
    max_concurrent_leases: u32,
    current_leases: Arc<dyn Fn() -> u32 + Send + Sync>,
    profile: ProviderCapabilityProfile,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    let id = worker_id.clone();
    spawn_heartbeat_loop(
        client,
        ProviderKind::Subprocess,
        worker_id,
        DEFAULT_HEARTBEAT_INTERVAL,
        cancel,
        move || {
            let heartbeat = build_heartbeat(&id, max_concurrent_leases, current_leases(), &profile);
            async move { heartbeat }
        },
    )
}

/// Starts [`spawn_heartbeat_task`] once `intake_ready` fires, so the broker only hears this worker after it can
/// receive work. A dropped sender (intake failed to open) means no heartbeat at all. The handle finishes once the
/// heartbeat has stopped, or at once if it never started.
pub fn spawn_heartbeat_after_intake(
    intake_ready: oneshot::Receiver<()>,
    client: Client,
    worker_id: WorkerId,
    max_concurrent_leases: u32,
    current_leases: Arc<dyn Fn() -> u32 + Send + Sync>,
    profile: ProviderCapabilityProfile,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let _intake = intake_is_open(intake_ready, cancel.clone());
        if !_intake.await {
            return;
        }
        let _ = spawn_heartbeat_task(
            client,
            worker_id,
            max_concurrent_leases,
            current_leases,
            profile,
            cancel,
        )
        .await;
    })
}

/// Whether intake opened before the worker was cancelled or gave up opening it.
async fn intake_is_open(intake_ready: oneshot::Receiver<()>, cancel: CancellationToken) -> bool {
    tokio::select! {
        _ = cancel.cancelled() => false,
        opened = intake_ready => opened.is_ok(),
    }
}

#[cfg(test)]
mod tests;
