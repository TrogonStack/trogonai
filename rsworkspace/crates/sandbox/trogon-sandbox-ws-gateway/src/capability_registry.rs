use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use async_nats::Client;
use futures::StreamExt;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::{error, warn};
use trogon_sandbox_contract::{ProviderCapabilityProfile, ProviderKind, ProviderOffering, WorkerHeartbeat, WorkerId};
use trogon_sandbox_protocol::subjects;

use crate::constants::{HEARTBEAT_FRESHNESS, PROVIDER_KINDS};
use crate::{CapabilitiesResponse, ProviderCapabilityEntry};

struct LiveWorker {
    capabilities: u32,
    profile: ProviderCapabilityProfile,
    emitted_at: SystemTime,
}

impl LiveWorker {
    fn is_fresh(&self, now: SystemTime) -> bool {
        now.duration_since(self.emitted_at)
            .is_ok_and(|age| age <= HEARTBEAT_FRESHNESS)
    }

    /// A worker whose clock runs slightly ahead is kept until its heartbeat becomes fresh. Anything
    /// further off in either direction is dropped, which bounds the map.
    fn is_retained(&self, now: SystemTime) -> bool {
        self.is_fresh(now)
            || self
                .emitted_at
                .duration_since(now)
                .is_ok_and(|skew| skew <= HEARTBEAT_FRESHNESS)
    }
}

/// Tracks which providers have a live worker, fed by worker heartbeats.
#[derive(Default)]
pub struct CapabilityRegistry {
    live: RwLock<HashMap<(ProviderKind, WorkerId), LiveWorker>>,
    malformed_heartbeats: AtomicU64,
}

impl CapabilityRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub async fn snapshot(&self) -> CapabilitiesResponse {
        let live = self.live.read().await;
        let now = SystemTime::now();
        let providers = PROVIDER_KINDS
            .iter()
            .map(|&kind| {
                let workers: Vec<&LiveWorker> = live
                    .iter()
                    .filter(|((provider, _), worker)| *provider == kind && worker.is_fresh(now))
                    .map(|(_, worker)| worker)
                    .collect();
                ProviderCapabilityEntry {
                    kind,
                    isolation_tiers: kind.isolation_tiers().to_vec(),
                    live_workers: u32::try_from(workers.len()).unwrap_or(u32::MAX),
                    worker_capabilities: workers
                        .iter()
                        .max_by_key(|worker| worker.emitted_at)
                        .map_or(0, |worker| worker.capabilities),
                    offering: ProviderOffering::merge(kind, workers.iter().map(|worker| &worker.profile)),
                }
            })
            .collect();
        CapabilitiesResponse { providers }
    }

    /// Heartbeats received that did not decode, since the registry was created.
    pub fn malformed_heartbeats(&self) -> u64 {
        self.malformed_heartbeats.load(Ordering::Relaxed)
    }

    pub async fn record_heartbeat(&self, heartbeat: WorkerHeartbeat) {
        let now = SystemTime::now();
        let mut live = self.live.write().await;
        live.insert(
            (heartbeat.provider, heartbeat.worker_id),
            LiveWorker {
                capabilities: heartbeat.capacity.capabilities.bits(),
                profile: heartbeat.profile,
                emitted_at: heartbeat.emitted_at,
            },
        );
        live.retain(|_, worker| worker.is_retained(now));
    }

    /// Follows every provider's heartbeat subject until `cancel` fires.
    pub fn spawn_heartbeat_watcher(client: Client, registry: Arc<Self>, cancel: CancellationToken) {
        for &provider in PROVIDER_KINDS {
            tokio::spawn(watch_provider(
                client.clone(),
                Arc::clone(&registry),
                cancel.clone(),
                provider,
            ));
        }
    }
}

async fn watch_provider(
    client: Client,
    registry: Arc<CapabilityRegistry>,
    cancel: CancellationToken,
    provider: ProviderKind,
) {
    let mut subscription = match client.subscribe(subjects::worker_heartbeat_filter(provider)).await {
        Ok(subscription) => subscription,
        Err(source) => {
            error!(provider = ?provider, error = %source, "subscribing to worker heartbeats failed; capabilities for this provider will read as offline");
            return;
        }
    };
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            message = subscription.next() => {
                let Some(message) = message else { break };
                match serde_json::from_slice::<WorkerHeartbeat>(&message.payload) {
                    Ok(heartbeat) => registry.record_heartbeat(heartbeat).await,
                    Err(source) => {
                        registry.malformed_heartbeats.fetch_add(1, Ordering::Relaxed);
                        warn!(provider = ?provider, error = %source, "dropped a worker heartbeat that did not decode");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
