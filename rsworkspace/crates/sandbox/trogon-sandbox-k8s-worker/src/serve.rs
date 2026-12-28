use std::sync::Arc;

use async_nats::jetstream;
use tokio_util::sync::CancellationToken;
use tracing::info;
use trogon_sandbox_contract::{ProviderKind, WorkerId};
use trogon_sandbox_cosign::CosignVerifier;
use trogon_sandbox_oci::{OciClient, OciClientConfig, RegistryHost};
use trogon_sandbox_protocol::{DEFAULT_HEARTBEAT_INTERVAL, spawn_heartbeat_loop};
use trogon_sandbox_providers::K8sMicroVmProvider;

use crate::constants::LEASE_SWEEP_INTERVAL;
use crate::{
    DigestCache, K8sWorkerProvider, OciImageUserResolver, ServeError, WarmPool, WorkerArgs, WorkerIdentity,
    build_heartbeat, profile_for,
};

/// Connects to NATS and the cluster and serves leases as one worker replica until `cancel` fires.
pub async fn serve(args: &WorkerArgs, cancel: CancellationToken) -> Result<(), ServeError> {
    let nats =
        trogon_sandbox_protocol::nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
            .await
            .map_err(|source| ServeError::Connect {
                url: trogon_sandbox_protocol::nats_connect::redact_server_userinfo(&args.nats_url),
                source,
            })?;
    let js = jetstream::new(nats.clone());
    let identity = args.worker_identity.clone().unwrap_or_else(WorkerIdentity::generate);
    let worker = WorkerId::new(identity.as_str())?;
    let k8s_config = args.k8s_config(&identity);
    let mut profile = profile_for(|tier| k8s_config.runtime_class_for(tier).to_owned());
    profile.placement.guest = k8s_config.guest();
    profile.placement.default_image = Some(args.image.clone());

    let insecure = args.insecure_registries();
    let oci = Arc::new(OciClient::new(OciClientConfig {
        insecure_registries: insecure.iter().map(RegistryHost::new).collect::<Result<Vec<_>, _>>()?,
        ..Default::default()
    })?);
    let inner = Arc::new(
        K8sMicroVmProvider::with_default_client(k8s_config)
            .await?
            .with_violation_nats_url(args.nats_url.clone())
            .with_image_user_resolver(Arc::new(OciImageUserResolver::new(Arc::clone(&oci)))),
    );
    let cosign_verifier = args
        .cosign_public_key
        .as_ref()
        .map(|path| CosignVerifier::from_pem_path(path).map(|verifier| verifier.with_insecure_registries(insecure)))
        .transpose()?;
    let digest_cache = Arc::new(DigestCache::new(args.digest_cache_size));
    let warm_pool = Arc::new(WarmPool::new(
        Arc::clone(&inner),
        Arc::clone(&oci),
        Arc::clone(&digest_cache),
        args.warm_pool_config(),
        args.image.clone(),
        args.snapshot_registry.clone(),
        args.snapshot_repository.clone(),
        args.runtime_class.clone(),
    ));

    let mut provider = K8sWorkerProvider::new(
        inner,
        args.image.clone(),
        js,
        oci,
        cosign_verifier,
        Arc::clone(&digest_cache),
        Some(Arc::clone(&warm_pool)),
    )
    .with_persisted_rollback_state(args.persist_rollback_state);
    if let Some(dir) = &args.dispatch_state_dir {
        provider.dispatch_store = Some(Arc::new(
            crate::k8s_dispatch_store::K8sDispatchStore::open(
                &dir.join("attempts.sqlite3"),
                worker.clone(),
                &args.k8s_namespace,
            )
            .map_err(crate::K8sWorkerError::from)?,
        ));
    }
    let provider = Arc::new(provider);

    // Before taking lease requests, so a lease launched now is never mixed up with one being recovered.
    let recovery = provider.recover_leases().await?;
    info!(
        cold = recovery.cold,
        warm = recovery.warm,
        swept = recovery.swept,
        "recovered leases"
    );
    Arc::clone(&warm_pool).spawn_controller(cancel.clone());
    Arc::clone(&provider).spawn_lease_sweeper(LEASE_SWEEP_INTERVAL, cancel.clone());

    let max_concurrent_leases = args.max_concurrent_leases;
    let (id, host) = (worker.clone(), Arc::clone(&provider));
    let protocol = trogon_sandbox_protocol::announced_dispatch_protocol(provider.dispatch_store.is_some());
    let ready_client = nats.clone();
    let ready_worker = worker.clone();
    let ready_cancel = cancel.clone();
    let health = args.observability.health();
    let ready = move || {
        spawn_heartbeat_loop(
            ready_client.clone(),
            ProviderKind::K8sMicroVm,
            ready_worker,
            DEFAULT_HEARTBEAT_INTERVAL,
            ready_cancel.clone(),
            move || {
                let (id, host, profile) = (id.clone(), Arc::clone(&host), profile.clone());
                let (digest_cache, warm_pool) = (Arc::clone(&digest_cache), Arc::clone(&warm_pool));
                async move {
                    let current = u32::try_from(host.active_lease_count().await).unwrap_or(u32::MAX);
                    let mut heartbeat = build_heartbeat(
                        &id,
                        max_concurrent_leases,
                        &profile,
                        current,
                        digest_cache.list(),
                        warm_pool.population().await,
                    );
                    heartbeat.dispatch_protocol = protocol;
                    heartbeat
                }
            },
        );
        info!(max_concurrent_leases, "worker starting");
        health.started_with_nats(&ready_client);
        health.shutdown_when(ready_cancel.cancelled_owned());
    };
    Ok(crate::run_worker::run_when_ready(nats, provider, worker, cancel, ready).await?)
}
