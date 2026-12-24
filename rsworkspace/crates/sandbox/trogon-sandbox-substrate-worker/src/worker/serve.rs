use std::sync::Arc;

use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use trogon_sandbox_contract::ProviderKind;
use trogon_sandbox_protocol::{AttemptLedger, nats_connect};
use trogon_std::env::ReadEnv;

use crate::actor_index::NatsActorIndex;
use crate::adapter::SubstrateProvider;
use crate::ate_client::TonicControl;
use crate::recovery::{self, RecoveryError, RecoveryReport};
use crate::template::{NatsTemplateIndex, TemplateRegistry};

use super::constants::CONNECT_TIMEOUT;
use super::{ServeError, WorkerArgs, run, spawn_heartbeat_task};

/// Connects to NATS and the control plane, recovers what a previous run left behind, and serves
/// leases until `cancel` fires.
pub async fn serve(args: &WorkerArgs, env: &impl ReadEnv, cancel: CancellationToken) -> Result<(), ServeError> {
    let config = args.substrate_config(env)?;
    let security = args.connect_security()?;

    let nats = nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
        .await
        .map_err(|source| ServeError::Connect {
            url: nats_connect::redact_server_userinfo(&args.nats_url),
            source,
        })?;
    let js = jetstream::new(nats.clone());

    let control = TonicControl::connect(&args.ate_api_endpoint, CONNECT_TIMEOUT, security)
        .await
        .map_err(|source| ServeError::Control {
            endpoint: args.ate_api_endpoint.clone(),
            source,
        })?;

    let templates = TemplateRegistry::new(Arc::new(NatsTemplateIndex::new(js.clone()).await?));
    let index = Arc::new(NatsActorIndex::new(js.clone()).await?);

    let provider =
        SubstrateProvider::new(config, Arc::new(control), templates, index)?.with_lifecycle_stream(js.clone());
    // A dispatch ledger fixes the worker id across restarts, so recovery adopts the actors this worker held.
    let provider = match &args.dispatch_ledger_file {
        Some(path) => {
            let ledger = Arc::new(AttemptLedger::open_for_adoption(
                path,
                ProviderKind::Substrate,
                args.worker_id.clone(),
            )?);
            let provider = provider.with_worker_id(ledger.worker_id().clone());
            provider.configure_dispatch_ledger(ledger)?;
            provider
        }
        None => match &args.worker_id {
            Some(worker_id) => provider.with_worker_id(worker_id.clone()),
            None => provider,
        },
    };
    let provider = Arc::new(provider);
    let worker_id = provider.worker_id().clone();

    // Before the first subscription, so no lease or exec request is served while the active
    // map still disagrees with the control plane.
    log_recovery(&recovery::recover(provider.as_ref()).await);

    tokio::spawn(recovery::reap_loop(Arc::clone(&provider), recovery::REAP_INTERVAL));
    spawn_heartbeat_task(nats.clone(), Arc::clone(&provider), cancel.clone());

    let health = args.observability.health();
    health.started_with_nats(&nats);
    health.shutdown_when(cancel.clone().cancelled_owned());
    info!(%worker_id, "sandbox-substrate-worker starting");
    Ok(run(nats, js, provider, worker_id, cancel, env).await?)
}

/// Reports how startup recovery went. A failed recovery is not fatal: the worker serves with an
/// empty active map and later passes reconsider what it could not read.
pub(super) fn log_recovery(outcome: &Result<RecoveryReport, RecoveryError>) {
    match outcome {
        Ok(report) => info!(
            adopted = report.adopted,
            pruned = report.pruned,
            retained = report.retained,
            "recovery complete"
        ),
        Err(error) => warn!(%error, "recovery failed; starting with an empty active map"),
    }
}
