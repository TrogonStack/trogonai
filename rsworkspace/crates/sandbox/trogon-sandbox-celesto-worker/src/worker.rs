use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_nats::Client;
use async_trait::async_trait;
use futures::StreamExt;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CapabilitySupport, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderKind,
    ProviderLease, TenantId, WorkerCapabilities, WorkerCapacity, WorkerDispatchProtocol, WorkerHeartbeat,
};
use trogon_sandbox_observability::Health;
use trogon_sandbox_protocol::{
    AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityHostError, DEFAULT_HEARTBEAT_INTERVAL,
    LedgerAuthorityHost, NatsAuthorityOracle, TargetedHost, announced_dispatch_protocol, register_state_dir,
    serve_targeted, spawn_heartbeat_loop, subjects, subscribe_verified_context,
};

use crate::api::CelestoApi;
use crate::operations;
use crate::provider::Provider;
use crate::provider_error::ProviderError;
use crate::{CelestoConfig, PROVIDER, capability_profile};

pub async fn serve(
    client: Client,
    key: &str,
    config: CelestoConfig,
    authority: AuthorityConfig,
    health: Health,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    register_state_dir(&config.state_dir);
    anyhow::ensure!(
        announced_dispatch_protocol(true) == WorkerDispatchProtocol::TargetedV1,
        "Celesto requires signed targeted dispatch and configured verification keys"
    );
    let api = CelestoApi::production(key)?;
    let provider = Arc::new(Provider::new(api, config)?);
    let worker = provider.ledger.worker_id().clone();
    let stop = CancellationToken::new();
    let (mut operations, assignments) = initialize(&health, &provider, || async {
        let operations = subscribe_verified_context(
            &client,
            format!("sandbox.provider.{}.*.*", subjects::provider_token(PROVIDER)),
        )
        .await?;
        let assignments = serve_targeted(&client, AssignmentHost(provider.clone()), &stop).await?;
        client.flush().await?;
        Ok((operations, assignments))
    })
    .await?;
    let heartbeat_provider = provider.clone();
    spawn_heartbeat_loop(
        client.clone(),
        PROVIDER,
        worker.clone(),
        DEFAULT_HEARTBEAT_INTERVAL,
        stop.clone(),
        move || {
            let provider = heartbeat_provider.clone();
            async move { heartbeat(&provider).await }
        },
    );
    let cleanup_provider = provider.clone();
    let host = LedgerAuthorityHost::new(provider.ledger.clone(), move |request: ProviderCleanupRequest| {
        let provider = cleanup_provider.clone();
        async move { Ok::<_, AuthorityHostError>(provider.cleanup(&request, None).await) }
    });
    let guard = AuthorityGuard::new(
        authority,
        worker.clone(),
        Arc::new(NatsAuthorityOracle::new(client.clone(), worker.clone())),
        Arc::new(host),
    );
    let guard_stop = stop.clone();
    let guard_task = tokio::spawn(async move { guard.run(guard_stop).await });
    let mut tasks: JoinSet<anyhow::Result<()>> = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            Some(message) = operations.next() => {
                let (client, provider) = (client.clone(), provider.clone());
                tasks.spawn(async move { operations::handle(&client, &provider, message).await });
            }
            Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                if let Ok(Err(error)) = result {
                    tracing::warn!(%error, "Celesto worker request failed");
                }
            }
        }
    }

    stop.cancel();
    provider.close_placement().await;
    drop(operations);
    let _ = guard_task.await;
    if tokio::time::timeout(Duration::from_secs(30), async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tasks.shutdown().await;
    }
    assignments.drain(Duration::from_secs(30)).await;
    anyhow::ensure!(
        provider.drain().await?,
        "Celesto worker stopped with unresolved cleanup"
    );
    Ok(())
}

async fn heartbeat(provider: &Provider) -> WorkerHeartbeat {
    let max_leases = provider.config.max_leases;
    let used = match provider.capacity_used().await {
        Ok(used) => used,
        Err(error) => {
            tracing::error!(%error, "Celesto lease ledger unreadable");
            max_leases
        }
    };
    let profile = capability_profile(provider.config.size, &provider.config.template, max_leases);
    WorkerHeartbeat {
        worker_id: provider.ledger.worker_id().clone(),
        dispatch_protocol: announced_dispatch_protocol(true),
        native_volume_bindings: Vec::new(),
        provider: PROVIDER,
        capacity: WorkerCapacity {
            max_concurrent_leases: max_leases,
            current_leases: used,
            capabilities: WorkerCapabilities::from(&profile),
        },
        emitted_at: SystemTime::now(),
        cached_digests: Vec::new(),
        profile,
        warm_pool_population: std::collections::HashMap::new(),
        supports_lease_epoch: CapabilitySupport::Supported,
    }
}

async fn initialize<T, F, Fut>(health: &Health, provider: &Provider, subscriptions: F) -> anyhow::Result<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = anyhow::Result<T>>,
{
    let recovered = provider.drain().await?;
    anyhow::ensure!(recovered, "Celesto worker could not recover prior allocations");
    let subscriptions = subscriptions().await?;
    health.mark_started();
    Ok(subscriptions)
}

struct AssignmentHost(Arc<Provider>);

#[async_trait]
impl TargetedHost for AssignmentHost {
    const PROVIDER: ProviderKind = PROVIDER;
    type Error = ProviderError;

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(&self.0.ledger)
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, Self::Error> {
        self.0.dispatch(payload).await
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.0.cleanup(request, Some(tenant)).await
    }
}

#[cfg(test)]
mod tests;
