use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use async_nats::Client;
use futures::StreamExt;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::{error, warn};
use trogon_sandbox_contract::{ProviderKind, WorkerHeartbeat};
use trogon_sandbox_protocol::subjects;

use crate::constants::{HEARTBEAT_FRESHNESS, PROVIDER_KINDS};
use crate::{CapabilitiesResponse, ProviderCapabilityEntry};

/// Tracks which providers have a live worker, fed by worker heartbeats.
#[derive(Default)]
pub struct CapabilityRegistry {
    live: RwLock<HashMap<ProviderKind, (u32, u32, SystemTime)>>,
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
                let (workers, caps) = live
                    .get(&kind)
                    .filter(|(_, _, seen)| now.duration_since(*seen).is_ok_and(|age| age <= HEARTBEAT_FRESHNESS))
                    .map_or((0, 0), |(workers, caps, _)| (*workers, *caps));
                ProviderCapabilityEntry {
                    kind,
                    isolation_tiers: kind.isolation_tiers().to_vec(),
                    live_workers: workers,
                    worker_capabilities: caps,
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
        let caps = heartbeat.capacity.capabilities.bits();
        self.live
            .write()
            .await
            .insert(heartbeat.provider, (1, caps, heartbeat.emitted_at));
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
