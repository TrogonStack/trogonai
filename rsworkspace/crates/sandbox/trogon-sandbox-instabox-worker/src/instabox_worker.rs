use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use async_nats::Client;
use futures::StreamExt;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CapabilitySupport, ProviderCleanupRequest, ProviderDispatchPayload, ProviderDispatchReply, ProviderKind,
    WorkerCapabilities, WorkerCapacity, WorkerHeartbeat,
};
use trogon_sandbox_protocol::{
    AuthorityConfig, AuthorityGuard, AuthorityHostError, DEFAULT_HEARTBEAT_INTERVAL, LedgerAuthorityHost,
    NatsAuthorityOracle, VerifiedRequest, announced_dispatch_protocol, answer_signed_cleanup, decode_verified,
    spawn_heartbeat_loop, subjects, subscribe_verified, subscribe_verified_context,
};

use crate::constants::{DEFAULT_DRAIN_TIMEOUT, OPERATIONS_SUBJECT};
use crate::worker_operations::handle;
use crate::{InstaboxProvider, InstaboxWorkerError};

/// Serves one InstaBox provider over NATS: lease dispatch, cleanup, lease operations, heartbeats and the authority
/// check that keeps the worker honest about what it holds.
pub struct InstaboxWorker {
    client: Client,
    provider: Arc<InstaboxProvider>,
    authority: AuthorityConfig,
    drain_timeout: Duration,
}

impl InstaboxWorker {
    pub fn new(client: Client, provider: Arc<InstaboxProvider>, authority: AuthorityConfig) -> Self {
        Self {
            client,
            provider,
            authority,
            drain_timeout: DEFAULT_DRAIN_TIMEOUT,
        }
    }

    /// How long in-flight requests may keep running after shutdown starts before they are abandoned.
    pub fn with_drain_timeout(mut self, drain_timeout: Duration) -> Self {
        self.drain_timeout = drain_timeout;
        self
    }

    /// Serves until `shutdown` completes, then lets in-flight requests finish and destroys everything the
    /// provider owns.
    pub async fn run(self, shutdown: impl Future<Output = ()>) -> Result<(), InstaboxWorkerError> {
        let Self {
            client,
            provider,
            authority,
            drain_timeout,
        } = self;
        let ledger = provider.dispatch_ledger().clone();
        let worker_id = ledger.worker_id().clone();
        let mut leases =
            subscribe_verified(&client, subjects::worker_dispatch(ProviderKind::Instabox, &worker_id)).await?;
        let mut cleanups =
            subscribe_verified_context(&client, subjects::worker_cleanup(ProviderKind::Instabox, &worker_id)).await?;
        let mut operations = subscribe_verified(&client, OPERATIONS_SUBJECT).await?;
        client.flush().await?;
        let stop = CancellationToken::new();
        let heartbeat_provider = provider.clone();
        spawn_heartbeat_loop(
            client.clone(),
            ProviderKind::Instabox,
            worker_id.clone(),
            DEFAULT_HEARTBEAT_INTERVAL,
            stop.clone(),
            move || {
                let provider = heartbeat_provider.clone();
                async move { heartbeat(&provider).await }
            },
        );
        let cleanup_provider = provider.clone();
        let host = LedgerAuthorityHost::new(ledger, move |request: ProviderCleanupRequest| {
            let provider = cleanup_provider.clone();
            async move { Ok::<_, AuthorityHostError>(provider.cleanup_dispatch(&request).await) }
        });
        let guard = AuthorityGuard::new(
            authority,
            worker_id.clone(),
            Arc::new(NatsAuthorityOracle::new(client.clone(), worker_id.clone())),
            Arc::new(host),
        );
        let guard_stop = stop.clone();
        let mut guard_task = tokio::spawn(async move { guard.run(guard_stop).await });
        let mut tasks: JoinSet<Result<(), InstaboxWorkerError>> = JoinSet::new();
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                Some(message) = leases.next() => {
                    tasks.spawn(serve_lease(client.clone(), provider.clone(), worker_id.clone(), message));
                }
                Some(message) = operations.next() => {
                    let (client, provider) = (client.clone(), provider.clone());
                    tasks.spawn(async move { handle(&client, &provider, message).await });
                }
                Some(message) = cleanups.next() => {
                    tasks.spawn(serve_cleanup(client.clone(), provider.clone(), message));
                }
                Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Ok(Err(error)) = result {
                        tracing::warn!(%error, "InstaBox request failed");
                    }
                }
            }
        }
        stop.cancel();
        let _ = (&mut guard_task).await;
        // Every subscription is stopped and the provider is shut down even when one unsubscribe fails, so owned
        // machines are never leaked over a closed connection.
        let unsubscribed = async {
            leases.unsubscribe().await?;
            // The context subscriber has no explicit unsubscribe; dropping it ends its subscription.
            drop(cleanups);
            operations.unsubscribe().await?;
            Ok::<_, async_nats::UnsubscribeError>(())
        }
        .await;
        if let Err(error) = &unsubscribed {
            tracing::warn!(%error, "could not stop an InstaBox subscription");
        }
        let drained = tokio::time::timeout(drain_timeout, async { while tasks.join_next().await.is_some() {} }).await;
        if drained.is_err() {
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        }
        provider.shutdown().await?;
        Ok(unsubscribed?)
    }
}

async fn heartbeat(provider: &InstaboxProvider) -> WorkerHeartbeat {
    let profile = crate::capability_profile(&provider.config);
    let max_concurrent_leases = u32::try_from(provider.config.max_leases()).unwrap_or(u32::MAX);
    let current_leases = u32::try_from(provider.current_leases().await).unwrap_or(u32::MAX);
    WorkerHeartbeat {
        worker_id: provider.dispatch_ledger().worker_id().clone(),
        dispatch_protocol: announced_dispatch_protocol(true),
        native_volume_bindings: Vec::new(),
        provider: ProviderKind::Instabox,
        capacity: WorkerCapacity {
            max_concurrent_leases,
            current_leases,
            capabilities: WorkerCapabilities::from(&profile),
        },
        emitted_at: SystemTime::now(),
        cached_digests: Vec::new(),
        profile,
        warm_pool_population: std::collections::HashMap::new(),
        supports_lease_epoch: CapabilitySupport::Supported,
    }
}

async fn serve_lease(
    client: Client,
    provider: Arc<InstaboxProvider>,
    worker_id: trogon_sandbox_contract::WorkerId,
    message: async_nats::Message,
) -> Result<(), InstaboxWorkerError> {
    let reply = match decode_verified::<ProviderDispatchPayload>(&message.payload, Some(&worker_id)) {
        Err(error) => ProviderDispatchReply::DispatchRejected {
            decode_error: error.to_string(),
        },
        Ok(dispatch) if dispatch.target.is_none() => ProviderDispatchReply::LaunchFailed {
            provider_error: "targeted dispatch identity is required".to_owned(),
        },
        Ok(dispatch) => match provider.lease_dispatch(&dispatch).await {
            Ok(lease) => ProviderDispatchReply::Granted(lease),
            Err(error) => trogon_sandbox_protocol::targeted_failure_reply(&error),
        },
    };
    if let Some(subject) = message.reply {
        client.publish(subject, serde_json::to_vec(&reply)?.into()).await?;
    }
    Ok(())
}

async fn serve_cleanup(
    client: Client,
    provider: Arc<InstaboxProvider>,
    verified: VerifiedRequest,
) -> Result<(), InstaboxWorkerError> {
    let VerifiedRequest { message, scope } = verified;
    let request: ProviderCleanupRequest = serde_json::from_slice(&message.payload)?;
    // A cleanup destroys what the assignment names, so it runs only for a request signed for exactly that
    // lease, worker, attempt and epoch.
    let (provider, request) = (&provider, &request);
    let subject = message.subject.as_str();
    let response = answer_signed_cleanup(scope, subject, &message.payload, request, |tenant| async move {
        provider.cleanup_dispatch_as(request, &tenant).await
    })
    .await;
    if let Some(subject) = message.reply {
        client.publish(subject, serde_json::to_vec(&response)?.into()).await?;
    }
    Ok(())
}
