use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use trogon_nats::NatsSettings;
use trogon_sandbox_contract::{ProviderKind, WorkerId};
use trogon_sandbox_oci::{ArtifactPullLimits, OciClient, OciClientConfig};
use trogon_sandbox_protocol::AttemptLedger;
use trogon_std::env::SystemEnv;

use crate::constants::{
    GUEST_PULL_MAX_LAYER_BYTES, GUEST_PULL_MAX_LAYERS, GUEST_PULL_MAX_TOTAL_BYTES, GUEST_PULL_TIMEOUT,
};
use crate::{
    ArgsError, Composer, ControlKind, DesktopHostControl, GuestRegistryPolicy, HostControl, Invoker, NatsHostControl,
    Publisher, RegistryGuestSource, RegistryImageRetirer, RunnerArtifacts, ServeError, WasmcloudConfig, WasmcloudPorts,
    WasmcloudProvider, WorkerArgs, run_worker,
};

/// Connects to NATS and serves leases until `cancel` fires, as the worker the ledger names.
pub async fn serve(args: &WorkerArgs, cancel: CancellationToken) -> Result<(), ServeError> {
    args.validate()?;
    let nats = trogon_nats::connect(&nats_config(&args.nats_url, &SystemEnv), Duration::from_secs(5)).await?;
    let preferred = args.worker_id.as_deref().map(WorkerId::new).transpose()?;
    let ledger = Arc::new(AttemptLedger::open(
        &args.dispatch_ledger_file,
        ProviderKind::Wasmcloud,
        preferred,
    )?);
    let directory = crate::attempt_files::directory_for(&args.dispatch_ledger_file);
    crate::attempt_files::prepare_directory(&directory).map_err(ServeError::AttemptJournal)?;
    let worker_id = ledger.worker_id().as_str().to_owned();
    let host: Arc<dyn HostControl> = match args.control {
        ControlKind::Nats => {
            let url = args.host_nats_url.as_ref().unwrap_or(&args.nats_url);
            let host_nats = if url == &args.nats_url {
                nats.clone()
            } else {
                trogon_nats::connect(&nats_config(url, &SystemEnv), Duration::from_secs(5)).await?
            };
            let freshness = Duration::from_secs(args.host_freshness_secs);
            let control = match (&args.host_id, &args.host_group) {
                (Some(id), _) => {
                    NatsHostControl::pinned(host_nats, worker_id, id)?
                        .observe_pinned_host(freshness)
                        .await?
                }
                (None, Some(group)) => NatsHostControl::discovered(host_nats, worker_id, group, freshness).await?,
                (None, None) => return Err(ArgsError::NoHostSelection.into()),
            };
            Arc::new(control.with_placement_directory(directory.join("placements")))
        }
        ControlKind::Desktop => Arc::new(match &args.desktop_socket {
            Some(socket) => DesktopHostControl::new(socket),
            None => DesktopHostControl::from_home()?,
        }),
    };
    let policy = GuestRegistryPolicy::new(args.publish_registry.registry(), &args.guest_registry_allow);
    let ports = WasmcloudPorts {
        guests: Arc::new(RegistryGuestSource::new(
            OciClient::new(OciClientConfig::default())?.with_anonymous_fallback(),
            OciClient::new(OciClientConfig::default())?
                .allow_loopback_http()
                .with_anonymous_fallback(),
            ArtifactPullLimits {
                max_layers: GUEST_PULL_MAX_LAYERS,
                max_layer_bytes: GUEST_PULL_MAX_LAYER_BYTES,
                max_total_bytes: GUEST_PULL_MAX_TOTAL_BYTES,
                timeout: GUEST_PULL_TIMEOUT,
            },
            policy.clone(),
        )),
        composer: Arc::new(Composer::new(RunnerArtifacts::load(&args.runner_dir).await?)),
        publisher: Arc::new(Publisher::new(args.publish_registry.registry())),
        images: Arc::new(RegistryImageRetirer::new(args.publish_registry.registry())?),
        host,
        invoker: Arc::new(Invoker::new()?),
    };
    let mut config = WasmcloudConfig::new(
        args.namespace.clone(),
        args.publish_registry.clone(),
        args.ingress_url.as_deref().unwrap_or("http://127.0.0.1:8200"),
        args.ingress_domain.clone(),
        args.allow_unsigned,
        args.max_concurrent_leases,
    );
    config.guest_registries = policy;
    config.attempt_files = Some(directory);
    let provider = Arc::new(WasmcloudProvider::new(
        ports,
        config,
        ledger,
        jetstream::new(nats.clone()),
    ));
    let report = provider.reconcile().await?;
    if !report.stuck.is_empty() {
        warn!(workloads = ?report.stuck, "workloads of the namespace could not be deleted yet; they hold capacity");
    }
    info!(
        source = ?report.source,
        deleted = report.deleted.len(),
        kept = report.kept,
        max_concurrent_leases = args.max_concurrent_leases,
        "worker starting"
    );
    let health = args.observability.health();
    health.started_with_nats(&nats);
    health.shutdown_when(cancel.clone().cancelled_owned());
    Ok(run_worker(nats, provider, args.max_concurrent_leases, cancel).await?)
}

fn nats_config(url: &str, env: &impl trogon_std::env::ReadEnv) -> trogon_nats::NatsConfig {
    let settings = NatsSettings {
        url: Some(url.to_owned()),
        ..NatsSettings::from_env(env)
    };
    settings.resolve(env)
}

#[cfg(test)]
mod tests {
    use trogon_nats::{NatsAuth, NatsTls};
    use trogon_std::env::InMemoryEnv;

    use super::*;

    #[test]
    fn both_connections_use_the_selected_endpoint_with_shared_tls_and_credentials() {
        let env = InMemoryEnv::new();
        env.set("NATS_URL", "nats://unused.example:4222");
        env.set("NATS_CREDS", "/example/worker.creds");
        for url in ["nats://broker.example:4222", "nats://host.example:4222"] {
            let config = nats_config(url, &env);
            assert_eq!(config.servers, [url]);
            assert!(matches!(config.tls, Ok(NatsTls::Enabled { .. })));
            assert!(matches!(config.auth, NatsAuth::Credentials(_)));
        }
        env.set("NATS_TLS_DISABLED", "true");
        assert!(matches!(
            nats_config("nats://127.0.0.1:4222", &env).tls,
            Ok(NatsTls::Disabled)
        ));
    }
}
