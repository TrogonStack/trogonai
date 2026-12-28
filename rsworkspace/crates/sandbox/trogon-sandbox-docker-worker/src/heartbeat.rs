use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::SystemTime;

use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use trogon_sandbox_contract::{
    CapabilitySupport, Digest, ProviderKind, ResourceCapability, WorkerCapabilities, WorkerCapacity,
    WorkerDispatchProtocol, WorkerHeartbeat, WorkerId,
};
use trogon_sandbox_protocol::DEFAULT_HEARTBEAT_INTERVAL;

use crate::adapter::{DockerWorkerProvider, capability_support};
use crate::browser;

use constants::WARM_POOL_SWEEP_INTERVAL;

mod constants;

/// Sweeps idle warm containers until `cancel` fires.
pub fn spawn_warm_pool_sweeper(provider: Arc<DockerWorkerProvider>, cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(WARM_POOL_SWEEP_INTERVAL);
        loop {
            tokio::select! {
                _ = ticker.tick() => provider.sweep_warm_pool().await,
                _ = cancel.cancelled() => break,
            }
        }
    });
}

/// Runs the warm-pool refills releases ask for until `cancel` fires.
pub fn spawn_warm_pool_refiller(provider: Arc<DockerWorkerProvider>, cancel: CancellationToken) {
    tokio::spawn(async move { provider.run_warm_pool_refills(&cancel).await });
}

/// Publishes this worker's heartbeat on its subject until `cancel` fires, starting once intake is open.
pub fn spawn_heartbeat_task(
    client: async_nats::Client,
    worker_id: WorkerId,
    max_concurrent_leases: u32,
    provider: Arc<DockerWorkerProvider>,
    cancel: CancellationToken,
) {
    tokio::spawn(async move {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = provider.wait_for_intake() => {}
        }
        let subject = trogon_sandbox_protocol::subjects::worker_heartbeat(ProviderKind::LocalDocker, &worker_id);
        let live_checkpoint = provider.watch_live_checkpoint();
        let (client, worker_id, subject, provider) = (&client, &worker_id, &subject, &provider);
        run_heartbeat_loop(live_checkpoint, &cancel, move |live_checkpoint| async move {
            let mut heartbeat = build_heartbeat(
                worker_id,
                provider.resources(),
                max_concurrent_leases,
                provider.occupied_lease_slots().await,
                provider.cached_digests(),
                provider.warm_pool_population().await,
                provider.browser_support(),
                live_checkpoint,
            );
            heartbeat.profile.placement.guest = provider.guest();
            heartbeat.profile.placement.default_image = Some(provider.default_image.clone());
            if provider.dispatch_ledger().is_some() {
                heartbeat.profile.snapshot.supports_in_place_rollback = CapabilitySupport::Unsupported;
            }
            if provider.targeted_intake_ready().await {
                heartbeat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
                heartbeat.supports_lease_epoch = CapabilitySupport::Supported;
            }
            match serde_json::to_vec(&heartbeat) {
                Ok(payload) => {
                    if let Err(error) = client.publish(subject.clone(), payload.into()).await {
                        warn!(%error, "failed to publish Docker heartbeat");
                    }
                }
                Err(error) => warn!(%error, "failed to serialize Docker heartbeat"),
            }
        })
        .await;
    });
}

/// Calls `publish` with the advertised live checkpoint support on every heartbeat interval, and at once whenever the
/// probe result changes, until `cancel` fires. One loop publishes both, so a change never races an interval heartbeat.
async fn run_heartbeat_loop<F, Fut>(
    mut live_checkpoint: watch::Receiver<bool>,
    cancel: &CancellationToken,
    mut publish: F,
) where
    F: FnMut(CapabilitySupport) -> Fut,
    Fut: Future<Output = ()>,
{
    let mut ticker = tokio::time::interval(DEFAULT_HEARTBEAT_INTERVAL);
    let mut watching = true;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = ticker.tick() => {}
            changed = live_checkpoint.changed(), if watching => {
                if changed.is_err() {
                    // The probe state is gone and can no longer change; keep the interval heartbeat.
                    watching = false;
                    continue;
                }
                // The next interval heartbeat counts from this one.
                ticker.reset();
            }
        }
        let support = capability_support(*live_checkpoint.borrow_and_update());
        publish(support).await;
    }
}

/// The heartbeat this worker publishes.
#[allow(clippy::too_many_arguments)]
pub fn build_heartbeat(
    worker_id: &WorkerId,
    machine_resources: ResourceCapability,
    max_concurrent_leases: u32,
    current_leases: u32,
    cached_digests: Vec<Digest>,
    warm_pool_population: HashMap<Digest, u32>,
    browser_support: Option<&browser::BrowserSupport>,
    live_checkpoint: CapabilitySupport,
) -> WorkerHeartbeat {
    let mut profile = browser::profile_with_browser(machine_resources, browser_support);
    profile.snapshot.can_checkpoint_running = live_checkpoint;
    WorkerHeartbeat {
        supports_lease_epoch: CapabilitySupport::Unsupported,
        worker_id: worker_id.clone(),
        provider: ProviderKind::LocalDocker,
        capacity: WorkerCapacity {
            max_concurrent_leases,
            current_leases,
            capabilities: WorkerCapabilities::from(&profile),
        },
        emitted_at: SystemTime::now(),
        cached_digests,
        profile,
        warm_pool_population,
        dispatch_protocol: Default::default(),
        native_volume_bindings: Default::default(),
    }
}

#[cfg(test)]
mod tests;
