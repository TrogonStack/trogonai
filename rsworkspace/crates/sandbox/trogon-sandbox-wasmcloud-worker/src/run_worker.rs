use std::sync::Arc;
use std::time::Duration;

use async_nats::Client;
use futures::StreamExt;
use futures::stream::{BoxStream, select_all};
use tokio_util::sync::CancellationToken;
use tracing::info;
use trogon_sandbox_contract::{LeaseId, ProviderKind};
use trogon_sandbox_protocol::subjects::provider_cancel;
use trogon_sandbox_protocol::{
    AuthorityConfig, AuthorityGuard, AuthorityMode, DEFAULT_HEARTBEAT_INTERVAL, NatsAuthorityOracle, Provider,
    RedispatchGuard, announced_dispatch_protocol, spawn_heartbeat_loop, subscribe_verified,
};
use trogon_std::env::SystemEnv;

use crate::build_heartbeat::build_heartbeat;
use crate::cancel_dispatch::handle_cancel;
use crate::constants::CLEANUP_RETRY_INTERVAL;
use crate::routed_reply::handle_verb;
use crate::wasmcloud_targeted_host::WasmcloudTargetedHost;
use crate::worker_event::WorkerEvent;
use crate::{RoutedVerb, WasmcloudProvider, WorkerError, run_cleanup_retries};

/// How long shutdown waits for the assignments still being answered.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

/// Serves lease dispatches, cancels and routed verbs for the provider's worker until `cancel`
/// fires, then stops every run still going and waits for each to delete its workload.
pub async fn run_worker(
    client: Client,
    provider: Arc<WasmcloudProvider>,
    max_concurrent_leases: u32,
    cancel: CancellationToken,
) -> Result<(), WorkerError> {
    let worker_id = provider.dispatch_ledger().worker_id().clone();
    let authority = AuthorityGuard::new(
        AuthorityConfig::new(AuthorityMode::from_env(&SystemEnv)?),
        worker_id.clone(),
        Arc::new(NatsAuthorityOracle::new(client.clone(), worker_id.clone())),
        provider.clone(),
    );
    tokio::spawn(authority.run(cancel.clone()));
    tokio::spawn(run_cleanup_retries(
        provider.clone(),
        CLEANUP_RETRY_INTERVAL,
        cancel.clone(),
    ));

    let cancel_subject = provider_cancel(ProviderKind::Wasmcloud, &LeaseId::new(">"));
    let mut streams: Vec<BoxStream<'static, WorkerEvent>> = vec![
        subscribe_verified(&client, cancel_subject.clone())
            .await?
            .map(WorkerEvent::Cancel)
            .boxed(),
    ];
    for verb in RoutedVerb::ALL {
        streams.push(
            subscribe_verified(&client, verb.subject())
                .await?
                .map(move |msg| WorkerEvent::Verb(verb, msg))
                .boxed(),
        );
    }
    let serving = trogon_sandbox_protocol::serve_targeted(
        &client,
        WasmcloudTargetedHost {
            provider: provider.clone(),
        },
        &cancel,
    )
    .await?;
    let dispatch_protocol = announced_dispatch_protocol(true);
    let (heartbeat_id, heartbeat_host) = (worker_id.clone(), provider.clone());
    // Announced only once every subject is served, so the broker never targets a worker that cannot
    // yet listen.
    spawn_heartbeat_loop(
        client.clone(),
        ProviderKind::Wasmcloud,
        worker_id,
        DEFAULT_HEARTBEAT_INTERVAL,
        cancel.clone(),
        move || {
            let (id, host) = (heartbeat_id.clone(), heartbeat_host.clone());
            async move {
                let current = u32::try_from(host.occupied().await).unwrap_or(u32::MAX);
                build_heartbeat(&id, max_concurrent_leases, current, dispatch_protocol)
            }
        },
    );
    let mut events = select_all(streams);
    let grants = Arc::new(RedispatchGuard::new());
    let legacy: Arc<dyn Provider> = provider.clone();
    info!(%cancel_subject, "worker ready");

    while let Some(event) = tokio::select! {
        _ = cancel.cancelled() => None,
        event = events.next() => event,
    } {
        match event {
            WorkerEvent::Cancel(msg) => {
                tokio::spawn(handle_cancel(msg, legacy.clone(), grants.clone()));
            }
            WorkerEvent::Verb(verb, msg) => {
                tokio::spawn(handle_verb(client.clone(), provider.clone(), verb, msg));
            }
        }
    }
    info!("worker shutting down");
    let deadline = tokio::time::Instant::now() + DRAIN_TIMEOUT;
    provider.shutdown_by(deadline).await;
    serving
        .drain(deadline.saturating_duration_since(tokio::time::Instant::now()))
        .await;
    Ok(())
}
