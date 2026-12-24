use std::sync::Arc;

use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use tracing::info;
use trogon_sandbox_contract::{ProviderKind, WorkerId};
use trogon_sandbox_protocol::{
    AttemptLedger, DEFAULT_HEARTBEAT_INTERVAL, announced_dispatch_protocol, spawn_heartbeat_loop,
};

use crate::{AcaWorkerProvider, BrokerCredentialIssuer, ServeError, WorkerArgs, build_heartbeat, run_worker};

/// Connects to NATS and serves leases until `cancel` fires: as the worker its dispatch ledger names, when it keeps
/// one, and as a new worker otherwise.
pub async fn serve(args: &WorkerArgs, cancel: CancellationToken) -> Result<(), ServeError> {
    let nats =
        trogon_sandbox_protocol::nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
            .await
            .map_err(|source| ServeError::Connect {
                url: trogon_sandbox_protocol::nats_connect::redact_server_userinfo(&args.nats_url),
                source,
            })?;
    let provider = Arc::new(
        AcaWorkerProvider::new(
            jetstream::new(nats.clone()),
            args.provider_config(),
            Arc::new(BrokerCredentialIssuer::new(nats.clone())),
        )
        .with_max_lease_lifetime(args.max_lease_lifetime_seconds),
    );
    let worker = match &args.dispatch_ledger_file {
        Some(path) => {
            let ledger = Arc::new(AttemptLedger::open(path, ProviderKind::AzureContainerApps, None)?);
            let worker = ledger.worker_id().clone();
            provider.configure_dispatch_ledger(ledger)?;
            worker
        }
        None => WorkerId::new(uuid::Uuid::new_v4().to_string())?,
    };
    let dispatch_protocol = announced_dispatch_protocol(provider.dispatch_ledger().is_some());
    let max_concurrent_leases = args.max_concurrent_leases;
    let region = args.region.clone();

    // Heartbeat only once every subject is served, so the broker never targets a worker that cannot yet listen.
    let (id, heartbeat_host, heartbeat_nats, heartbeat_cancel) =
        (worker.clone(), provider.clone(), nats.clone(), cancel.clone());
    tokio::spawn(async move {
        heartbeat_host.wait_ready().await;
        let beat_id = id.clone();
        spawn_heartbeat_loop(
            heartbeat_nats,
            ProviderKind::AzureContainerApps,
            id,
            DEFAULT_HEARTBEAT_INTERVAL,
            heartbeat_cancel,
            move || {
                let (id, host, region) = (beat_id.clone(), heartbeat_host.clone(), region.clone());
                async move {
                    let current = u32::try_from(host.active_lease_count().await).unwrap_or(u32::MAX);
                    build_heartbeat(
                        &id,
                        max_concurrent_leases,
                        current,
                        region.as_deref(),
                        dispatch_protocol,
                    )
                }
            },
        );
    });
    info!(max_concurrent_leases, "worker starting");
    let health = args.observability.health();
    health.started_with_nats(&nats);
    health.shutdown_when(cancel.clone().cancelled_owned());
    Ok(run_worker(nats, provider, worker, cancel).await?)
}
