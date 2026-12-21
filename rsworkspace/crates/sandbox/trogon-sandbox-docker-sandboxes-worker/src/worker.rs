use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::time::SystemTime;

use async_nats::{Client, Message};
use futures::StreamExt;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use trogon_sandbox_contract::{
    CapabilitySupport, LeaseAttemptIdentity, ProviderCleanupRequest, ProviderDispatchPayload, ProviderDispatchReply,
    WorkerCapabilities, WorkerCapacity, WorkerDispatchProtocol, WorkerHeartbeat,
};
use trogon_sandbox_observability::Health;
use trogon_sandbox_protocol::{
    AuthorityConfig, AuthorityGuard, AuthorityHostError, DEFAULT_HEARTBEAT_INTERVAL, LedgerAuthorityHost,
    NatsAuthorityOracle, VerifiedRequest, announced_dispatch_protocol, answer_signed_cleanup, decode_verified,
    spawn_heartbeat_loop, subjects, subscribe_verified, subscribe_verified_context, targeted_failure_reply,
};

use crate::constants::{DRAIN_TIMEOUT, PROVIDER, STARTUP_CLEANUP_RETRY_INTERVAL};
use crate::{DockerSandboxesProvider, WorkerError, operations};

pub struct DockerSandboxesWorker {
    client: Client,
    provider: Arc<DockerSandboxesProvider>,
    authority: AuthorityConfig,
    health: Option<Health>,
}

impl DockerSandboxesWorker {
    pub fn new(client: Client, provider: Arc<DockerSandboxesProvider>, authority: AuthorityConfig) -> Self {
        Self {
            client,
            provider,
            authority,
            health: None,
        }
    }

    pub fn with_health(mut self, health: Health) -> Self {
        self.health = Some(health);
        self
    }

    pub async fn run(self, shutdown: impl Future<Output = ()>) -> Result<(), WorkerError> {
        if announced_dispatch_protocol(true) != WorkerDispatchProtocol::TargetedV1 {
            return Err(WorkerError::UnsignedDispatch);
        }
        let Self {
            client,
            provider,
            authority,
            health,
        } = self;
        tokio::pin!(shutdown);
        let startup_cleanup = tokio::select! {
            () = &mut shutdown => return Ok(()),
            result = provider.recover_existing_attempts() => result?,
        };
        let worker_id = provider.worker_id().clone();
        let mut leases = subscribe_verified(&client, subjects::worker_dispatch(PROVIDER, &worker_id)).await?;
        let mut cleanups = subscribe_verified_context(&client, subjects::worker_cleanup(PROVIDER, &worker_id)).await?;
        let operation_filter = format!("sandbox.provider.{}.*.*", subjects::provider_token(PROVIDER));
        let mut operations = subscribe_verified_context(&client, operation_filter).await?;
        client.flush().await?;
        if let Some(health) = health {
            health.started_with_nats(&client);
        }

        let stop = CancellationToken::new();
        let recovery_task = tokio::spawn(retry_startup_cleanup(provider.clone(), startup_cleanup, stop.clone()));
        let observer = provider.clone();
        spawn_heartbeat_loop(
            client.clone(),
            PROVIDER,
            worker_id.clone(),
            DEFAULT_HEARTBEAT_INTERVAL,
            stop.clone(),
            move || {
                let provider = observer.clone();
                async move { heartbeat(&provider).await }
            },
        );
        let cleaner = provider.clone();
        let host = LedgerAuthorityHost::new(provider.ledger.clone(), move |request: ProviderCleanupRequest| {
            let provider = cleaner.clone();
            async move { Ok::<_, AuthorityHostError>(provider.cleanup(&request, None).await) }
        });
        let guard = AuthorityGuard::new(
            authority,
            worker_id.clone(),
            Arc::new(NatsAuthorityOracle::new(client.clone(), worker_id)),
            Arc::new(host),
        );
        let guard_stop = stop.clone();
        let guard_task = tokio::spawn(async move { guard.run(guard_stop).await });
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                message = leases.next() => match message {
                    Some(message) => { tasks.spawn(dispatch(client.clone(), provider.clone(), message)); }
                    None => break,
                },
                message = cleanups.next() => match message {
                    Some(message) => { tasks.spawn(cleanup(client.clone(), provider.clone(), message)); }
                    None => break,
                },
                message = operations.next() => match message {
                    Some(message) => { tasks.spawn(operations::handle(client.clone(), provider.clone(), message)); }
                    None => break,
                },
                Some(result) = tasks.join_next(), if !tasks.is_empty() => match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::warn!(%error, "Docker Sandboxes worker request failed"),
                    Err(error) => tracing::error!(%error, "Docker Sandboxes worker task failed"),
                },
            }
        }
        stop.cancel();
        let _ = recovery_task.await;
        let _ = guard_task.await;
        let stop_leases = leases.unsubscribe().await;
        drop(cleanups);
        drop(operations);
        if tokio::time::timeout(DRAIN_TIMEOUT, async { while tasks.join_next().await.is_some() {} })
            .await
            .is_err()
        {
            tasks.shutdown().await;
        }
        provider.recover().await?;
        stop_leases?;
        Ok(())
    }
}

async fn retry_startup_cleanup(
    provider: Arc<DockerSandboxesProvider>,
    mut pending: Vec<LeaseAttemptIdentity>,
    stop: CancellationToken,
) {
    while !pending.is_empty() {
        let retry = async {
            tokio::time::sleep(STARTUP_CLEANUP_RETRY_INTERVAL).await;
            provider.retry_recovery(&pending).await
        };
        match tokio::select! {
            () = stop.cancelled() => return,
            result = retry => result,
        } {
            Ok(remaining) => pending = remaining,
            Err(error) => tracing::warn!(%error, "Docker Sandboxes startup cleanup retry failed"),
        }
    }
}

async fn heartbeat(provider: &DockerSandboxesProvider) -> WorkerHeartbeat {
    let profile = provider.profile();
    WorkerHeartbeat {
        worker_id: provider.worker_id().clone(),
        dispatch_protocol: WorkerDispatchProtocol::TargetedV1,
        native_volume_bindings: Vec::new(),
        provider: PROVIDER,
        capacity: WorkerCapacity {
            max_concurrent_leases: provider.max_leases,
            current_leases: provider.current_leases().await,
            capabilities: WorkerCapabilities::from(&profile),
        },
        emitted_at: SystemTime::now(),
        cached_digests: Vec::new(),
        profile,
        warm_pool_population: HashMap::new(),
        supports_lease_epoch: CapabilitySupport::Supported,
    }
}

async fn dispatch(client: Client, provider: Arc<DockerSandboxesProvider>, message: Message) -> Result<(), WorkerError> {
    let Some(reply) = message.reply else { return Ok(()) };
    let response = match decode_verified::<ProviderDispatchPayload>(&message.payload, Some(provider.worker_id())) {
        Err(error) => ProviderDispatchReply::DispatchRejected {
            decode_error: error.to_string(),
        },
        Ok(dispatch) => match provider.lease_dispatch(&dispatch).await {
            Ok(lease) => ProviderDispatchReply::Granted(lease),
            Err(error) => targeted_failure_reply(&error),
        },
    };
    client.publish(reply, serde_json::to_vec(&response)?.into()).await?;
    Ok(())
}

async fn cleanup(
    client: Client,
    provider: Arc<DockerSandboxesProvider>,
    verified: VerifiedRequest,
) -> Result<(), WorkerError> {
    let VerifiedRequest { message, scope } = verified;
    let Some(reply) = message.reply else { return Ok(()) };
    let request: ProviderCleanupRequest = serde_json::from_slice(&message.payload)?;
    let response = answer_signed_cleanup(scope, message.subject.as_str(), &message.payload, &request, |tenant| {
        let provider = &provider;
        let request = &request;
        async move { provider.cleanup(request, Some(&tenant)).await }
    })
    .await;
    client.publish(reply, serde_json::to_vec(&response)?.into()).await?;
    Ok(())
}
