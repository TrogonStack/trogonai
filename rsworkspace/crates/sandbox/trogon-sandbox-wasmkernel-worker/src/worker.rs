use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use async_nats::{Client, jetstream};
use async_trait::async_trait;
use futures::StreamExt as _;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CapabilitySupport, ProviderCleanupRequest, ProviderCleanupResponse, ProviderDispatchPayload, ProviderDispatchReply,
    ProviderKind, ProviderLease, TenantId, WorkerCapabilities, WorkerCapacity, WorkerDispatchProtocol, WorkerHeartbeat,
};
use trogon_sandbox_observability::Health;
use trogon_sandbox_protocol::{
    AttemptLedger, AuthorityConfig, AuthorityGuard, AuthorityHostError, DEFAULT_HEARTBEAT_INTERVAL,
    LedgerAuthorityHost, NatsAuthorityOracle, TargetedHost, announced_dispatch_protocol, register_state_dir,
    serve_targeted, spawn_heartbeat_loop, subjects, subscribe_verified_context, targeted_failure_reply,
};

use crate::WasmkernelConfig;
use crate::constants::{CLEANUP_RETRY_INTERVAL, DRAIN_LIMIT, MAX_SERVED_REQUESTS, PROVIDER};
use crate::operations;
use crate::provider::Provider;
use crate::provider_error::ProviderError;
use crate::spec_admission_error::SpecAdmissionError;

/// Serves wasmkernel leases until `shutdown`, then ends them.
pub async fn serve(
    client: Client,
    config: WasmkernelConfig,
    authority: AuthorityConfig,
    health: Health,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    register_state_dir(&config.state_dir);
    anyhow::ensure!(
        announced_dispatch_protocol(true) == WorkerDispatchProtocol::TargetedV1,
        "wasmkernel requires signed targeted dispatch and configured verification keys"
    );
    let host = config.host.clone();
    let provider = Arc::new(Provider::open(config)?);
    provider.clean_up_lost().await?;
    provider.remove_unknown_folders().await?;
    tokio::pin!(shutdown);
    // No capacity is announced before a sandbox has run here. This also builds the base the leases start from.
    tokio::select! {
        () = &mut shutdown => return Ok(()),
        checked = host.check() => checked?,
    }

    let stop = CancellationToken::new();
    let mut operations = subscribe_verified_context(
        &client,
        format!("sandbox.provider.{}.*.*", subjects::provider_token(PROVIDER)),
    )
    .await?;
    let assignments = serve_targeted(&client, Assignments(provider.clone()), &stop).await?;
    client.flush().await?;
    health.mark_started();
    announce(&client, &provider, &stop);
    let guard = tokio::spawn(guard(&client, &provider, authority).run(stop.clone()));
    let retries = tokio::spawn(retry_cleanups(provider.clone(), stop.clone()));

    let jetstream = jetstream::new(client.clone());
    let mut served = JoinSet::new();
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            message = operations.next(), if served.len() < MAX_SERVED_REQUESTS => match message {
                Some(message) => {
                    served.spawn(operations::handle(client.clone(), jetstream.clone(), provider.clone(), message));
                }
                None => break,
            },
            Some(done) = served.join_next(), if !served.is_empty() => {
                if let Ok(Err(error)) = done {
                    tracing::warn!(%error, "a request was not answered");
                }
            }
        }
    }

    stop.cancel();
    drop(operations);
    let _ = tokio::join!(guard, retries);
    // Ending the leases also ends the commands that requests still wait for.
    let ended = provider.shut_down().await;
    assignments.drain(DRAIN_LIMIT).await;
    let _ = tokio::time::timeout(DRAIN_LIMIT, async { while served.join_next().await.is_some() {} }).await;
    ended?;
    // A dispatch that was being answered may have started one more.
    provider.shut_down().await?;
    anyhow::ensure!(
        provider.held().await? == 0,
        "the worker stopped with leases that are not cleaned up"
    );
    Ok(())
}

/// Tries again to clean up what could not be, such as a lease whose host did not go.
async fn retry_cleanups(provider: Arc<Provider>, stop: CancellationToken) {
    loop {
        tokio::select! {
            () = stop.cancelled() => return,
            () = tokio::time::sleep(CLEANUP_RETRY_INTERVAL) => {}
        }
        if let Err(error) = provider.clean_up_lost().await {
            tracing::warn!(%error, "the leases to clean up are not known");
        }
    }
}

fn announce(client: &Client, provider: &Arc<Provider>, stop: &CancellationToken) {
    let worker_id = provider.ledger().worker_id().clone();
    let provider = provider.clone();
    spawn_heartbeat_loop(
        client.clone(),
        PROVIDER,
        worker_id,
        DEFAULT_HEARTBEAT_INTERVAL,
        stop.clone(),
        move || {
            let provider = provider.clone();
            async move { heartbeat(&provider).await }
        },
    );
}

async fn heartbeat(provider: &Provider) -> WorkerHeartbeat {
    let max = provider.max_leases();
    let held = provider.held().await.unwrap_or_else(|error| {
        tracing::error!(%error, "the ledger cannot be read, so no capacity is offered");
        max
    });
    let profile = provider.profile();
    WorkerHeartbeat {
        worker_id: provider.ledger().worker_id().clone(),
        dispatch_protocol: announced_dispatch_protocol(true),
        native_volume_bindings: Vec::new(),
        provider: PROVIDER,
        capacity: WorkerCapacity {
            max_concurrent_leases: max,
            current_leases: held,
            capabilities: WorkerCapabilities::from(&profile),
        },
        emitted_at: SystemTime::now(),
        cached_digests: Vec::new(),
        profile,
        warm_pool_population: HashMap::new(),
        supports_lease_epoch: CapabilitySupport::Supported,
    }
}

/// Ends the leases the broker no longer knows and tells it about the ones this worker lost.
fn guard(client: &Client, provider: &Arc<Provider>, config: AuthorityConfig) -> AuthorityGuard {
    let worker_id = provider.ledger().worker_id().clone();
    let cleaner = provider.clone();
    let host = LedgerAuthorityHost::new(provider.ledger().clone(), move |request: ProviderCleanupRequest| {
        let provider = cleaner.clone();
        async move { Ok::<_, AuthorityHostError>(provider.cleanup(&request, None).await) }
    });
    AuthorityGuard::new(
        config,
        worker_id.clone(),
        Arc::new(NatsAuthorityOracle::new(client.clone(), worker_id)),
        Arc::new(host),
    )
}

struct Assignments(Arc<Provider>);

#[async_trait]
impl TargetedHost for Assignments {
    const PROVIDER: ProviderKind = PROVIDER;
    type Error = ProviderError;

    fn dispatch_failure(error: &Self::Error) -> ProviderDispatchReply {
        match error {
            ProviderError::Spec(SpecAdmissionError::NativeOptions(error)) => ProviderDispatchReply::NativeRejected {
                native_error: error.reason().to_owned(),
            },
            error => targeted_failure_reply(error),
        }
    }

    fn dispatch_ledger(&self) -> Option<&Arc<AttemptLedger>> {
        Some(self.0.ledger())
    }

    async fn dispatch(&self, payload: ProviderDispatchPayload) -> Result<ProviderLease, Self::Error> {
        let lease_id = payload.lease_id.clone();
        self.0.dispatch(payload).await.inspect_err(|error| {
            let reason = std::error::Error::source(error).map(ToString::to_string);
            tracing::warn!(%lease_id, %error, reason, "a lease was not started");
        })
    }

    async fn cleanup(&self, request: &ProviderCleanupRequest, tenant: &TenantId) -> ProviderCleanupResponse {
        self.0.cleanup(request, Some(tenant)).await
    }
}
