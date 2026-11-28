use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_nats::{Client, Message};
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CapabilitySupport, LeaseId, ProviderKind, WorkerCapabilities, WorkerCapacity, WorkerDispatchProtocol,
    WorkerHeartbeat, WorkerId,
};
use trogon_sandbox_protocol::{
    AuthorityConfig, AuthorityGuard, DEFAULT_HEARTBEAT_INTERVAL, NatsAuthorityOracle, RedispatchGuard, VerifiedRequest,
    announced_dispatch_protocol, queue_subscribe_verified, spawn_heartbeat_loop, subjects, subscribe_verified,
    subscribe_verified_context,
};

use crate::constants::{DEFAULT_DRAIN_TIMEOUT, LEASE_QUEUE_GROUP};
use crate::targeted_handlers::{serve_targeted_cleanup, serve_targeted_dispatch};
use crate::worker_handlers::{serve_cancel, serve_checkpoint, serve_domain, serve_lease};
use crate::{ModalProvider, ModalWorkerError};

/// Serves one Modal provider over NATS: queued lease dispatch, cancellation, port lookups, live checkpoints,
/// heartbeats, and the authority check that keeps the worker honest about what it holds. A provider with a dispatch
/// ledger also serves the dispatches and cleanups addressed to this worker alone.
pub struct ModalWorker {
    client: Client,
    provider: Arc<ModalProvider>,
    worker_id: WorkerId,
    authority: AuthorityConfig,
    drain_timeout: Duration,
}

impl ModalWorker {
    pub fn new(client: Client, provider: Arc<ModalProvider>, worker_id: WorkerId, authority: AuthorityConfig) -> Self {
        Self {
            client,
            provider,
            worker_id,
            authority,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
        }
    }

    /// How long in-flight requests may keep running after shutdown starts before they are abandoned.
    pub fn with_drain_timeout(mut self, drain_timeout: Duration) -> Self {
        self.drain_timeout = drain_timeout;
        self
    }

    /// Serves until `shutdown` completes, then lets in-flight requests finish.
    pub async fn run(self, shutdown: impl Future<Output = ()>) -> Result<(), ModalWorkerError> {
        let Self {
            client,
            provider,
            worker_id,
            authority,
            drain_timeout,
        } = self;
        provider.bind_worker(&worker_id)?;
        let kind = ProviderKind::Modal;
        let mut leases =
            queue_subscribe_verified(&client, subjects::provider_dispatch(kind), LEASE_QUEUE_GROUP).await?;
        let mut cancels = subscribe_verified(&client, subjects::provider_cancel(kind, &LeaseId::new(">"))).await?;
        let mut domains = subscribe_verified(&client, subjects::provider_get_domain(kind, &LeaseId::new("*"))).await?;
        let mut checkpoints =
            subscribe_verified(&client, subjects::provider_checkpoint_running(kind, &LeaseId::new(">"))).await?;
        let (mut targeted_dispatches, mut targeted_cleanups) = targeted_subjects(&client, &provider).await?;
        client.flush().await?;
        // Every subject is served from here on, so the broker never targets a worker that cannot yet listen.
        let dispatch_protocol = announced_dispatch_protocol(provider.dispatch_ledger().is_some());
        let stop = CancellationToken::new();
        let heartbeat_provider = provider.clone();
        let heartbeat_worker = worker_id.clone();
        spawn_heartbeat_loop(
            client.clone(),
            kind,
            worker_id.clone(),
            DEFAULT_HEARTBEAT_INTERVAL,
            stop.clone(),
            move || {
                let (provider, worker_id) = (heartbeat_provider.clone(), heartbeat_worker.clone());
                async move { heartbeat(&provider, worker_id, dispatch_protocol).await }
            },
        );
        let guard = AuthorityGuard::new(
            authority,
            worker_id.clone(),
            Arc::new(NatsAuthorityOracle::new(client.clone(), worker_id.clone())),
            provider.clone(),
        );
        let guard_stop = stop.clone();
        let mut guard_task = tokio::spawn(async move { guard.run(guard_stop).await });
        let grants = Arc::new(RedispatchGuard::new());
        let mut tasks: JoinSet<Result<(), ModalWorkerError>> = JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                Some(message) = leases.next() => {
                    tasks.spawn(serve_lease(client.clone(), provider.clone(), grants.clone(), message));
                }
                Some(message) = cancels.next() => {
                    tasks.spawn(serve_cancel(provider.clone(), grants.clone(), message));
                }
                Some(message) = domains.next() => {
                    tasks.spawn(serve_domain(client.clone(), provider.clone(), message));
                }
                Some(message) = checkpoints.next() => {
                    tasks.spawn(serve_checkpoint(client.clone(), provider.clone(), message));
                }
                Some(message) = targeted_dispatches.next() => {
                    tasks.spawn(serve_targeted_dispatch(client.clone(), provider.clone(), worker_id.clone(), message));
                }
                Some(verified) = targeted_cleanups.next() => {
                    tasks.spawn(serve_targeted_cleanup(client.clone(), provider.clone(), verified));
                }
                Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Ok(Err(error)) = result {
                        tracing::warn!(%error, "Modal request failed");
                    }
                }
            }
        }
        stop.cancel();
        let _ = (&mut guard_task).await;
        leases.unsubscribe().await?;
        cancels.unsubscribe().await?;
        domains.unsubscribe().await?;
        checkpoints.unsubscribe().await?;
        drop((targeted_dispatches, targeted_cleanups));
        let drained = tokio::time::timeout(drain_timeout, async { while tasks.join_next().await.is_some() {} }).await;
        if drained.is_err() {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        }
        Ok(())
    }
}

/// The dispatches and cleanups addressed to this worker alone, when the provider keeps a dispatch ledger; streams
/// that never yield otherwise.
async fn targeted_subjects(
    client: &Client,
    provider: &ModalProvider,
) -> Result<(BoxStream<'static, Message>, BoxStream<'static, VerifiedRequest>), ModalWorkerError> {
    let Some(ledger) = provider.dispatch_ledger() else {
        return Ok((stream::pending().boxed(), stream::pending().boxed()));
    };
    let worker_id = ledger.worker_id();
    let dispatches = subscribe_verified(client, subjects::worker_dispatch(ProviderKind::Modal, worker_id)).await?;
    let cleanups = subscribe_verified_context(client, subjects::worker_cleanup(ProviderKind::Modal, worker_id)).await?;
    Ok((dispatches.boxed(), cleanups.boxed()))
}

async fn heartbeat(
    provider: &ModalProvider,
    worker_id: WorkerId,
    dispatch_protocol: WorkerDispatchProtocol,
) -> WorkerHeartbeat {
    let profile = provider.profile().clone();
    WorkerHeartbeat {
        worker_id,
        dispatch_protocol,
        native_volume_bindings: Vec::new(),
        provider: ProviderKind::Modal,
        capacity: WorkerCapacity {
            max_concurrent_leases: provider.config().max_concurrent_leases,
            current_leases: u32::try_from(provider.current_leases().await).unwrap_or(u32::MAX),
            capabilities: WorkerCapabilities::from(&profile),
        },
        emitted_at: SystemTime::now(),
        cached_digests: Vec::new(),
        profile,
        warm_pool_population: HashMap::new(),
        supports_lease_epoch: CapabilitySupport::Supported,
    }
}
