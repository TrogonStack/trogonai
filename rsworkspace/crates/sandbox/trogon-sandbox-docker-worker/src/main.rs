#![recursion_limit = "256"]

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use async_nats::jetstream;
use clap::Parser;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use trogon_sandbox_contract::{ProviderKind, WorkerId};
use trogon_sandbox_cosign::CosignVerifier;
use trogon_sandbox_docker_worker::heartbeat::{
    spawn_heartbeat_task, spawn_warm_pool_refiller, spawn_warm_pool_sweeper,
};
use trogon_sandbox_docker_worker::{
    CheckpointKey, CheckpointKeys, CheckpointPolicy, adapter, browser, digest_cache, resources, warm_pool, worker,
};
use trogon_sandbox_oci::RegistryHost;
use trogon_sandbox_providers::{ContainerHardening, DockerEngine as _};
use trogon_sandbox_volumes::{VolumeEndpoint, VolumeRegion};
use trogon_std::env::{ReadEnv, SystemEnv};

#[derive(Parser, Debug)]
#[command(
    version,
    about = "Sandbox Docker worker: serves sandbox lease requests via local Docker"
)]
struct Args {
    /// Remove containers belonging to the locked state directory, then exit.
    #[arg(long, conflicts_with = "owner", requires = "state_dir")]
    cleanup_owned_containers: bool,

    #[arg(long, env = "SANDBOX_NATS_URL", default_value = "nats://127.0.0.1:4222")]
    nats_url: String,
    /// NATS user credentials file, holding a user JWT and its seed, for a server that uses
    /// JWT accounts. Unset connects with whatever userinfo `--nats-url` carries.
    #[arg(long, env = "SANDBOX_NATS_CREDS_FILE")]
    nats_creds_file: Option<std::path::PathBuf>,

    #[arg(
        long,
        env = "SANDBOX_DOCKER_WORKER_OWNER",
        help = "Owner identity labelled onto every container this worker creates. At startup the worker removes all containers carrying this owner, which are leftovers of a previous run. Overrides the owner persisted in --state-dir; strict targeted dispatch still uses that directory. Give each worker sharing a Docker daemon a distinct value. Unset: the owner is loaded from, or created in, --state-dir. Containers without an owner label (older versions) are never swept"
    )]
    owner: Option<String>,

    #[arg(
        long,
        env = "SANDBOX_DOCKER_STATE_DIR",
        default_value = "/var/lib/sandbox-docker",
        help = "Directory holding this worker's persisted owner id and strict targeted-dispatch ledger. Locked while the worker runs; give each worker sharing a Docker daemon its own directory. An explicit --owner overrides only the container owner identity"
    )]
    state_dir: PathBuf,

    #[cfg(unix)]
    #[arg(
        long,
        env = "SANDBOX_DOCKER_WORKSPACE_SLOTS_CONFIG",
        requires = "workspace_slots_tenant"
    )]
    workspace_slots_config: Option<PathBuf>,

    #[cfg(unix)]
    #[arg(
        long,
        env = "SANDBOX_DOCKER_WORKSPACE_SLOTS_TENANT",
        requires = "workspace_slots_config"
    )]
    workspace_slots_tenant: Option<trogon_sandbox_contract::TenantId>,

    #[cfg(unix)]
    #[arg(
        long,
        env = "SANDBOX_DOCKER_WORKSPACE_SLOTS_SHARED_OBJECTS",
        requires = "workspace_slots_config"
    )]
    workspace_slots_shared_objects: bool,

    #[arg(
        long,
        env = "SANDBOX_DOCKER_PERSIST_ROLLBACK_STATE",
        default_value_t = false,
        help = "Keep each lease's request under --state-dir so an in-place rollback still works after a worker restart. The request can carry env values, so the files are 0600 in a 0700 directory and are removed when the lease is cancelled. Off by default: rollback state stays in memory"
    )]
    persist_rollback_state: bool,

    #[arg(
        long,
        env = "SANDBOX_DOCKER_ROLLBACK_STATE_RETENTION_SECS",
        default_value_t = 604_800,
        help = "Seconds after which a persisted rollback entry that was not rewritten is removed at startup. Only used with --persist-rollback-state"
    )]
    rollback_state_retention_secs: u64,

    #[arg(long, env = "SANDBOX_IMAGE", default_value = "sandbox-agent:dev")]
    image: String,

    /// Test harness only: every container this worker creates goes with this test lifeline container (see
    /// `BollardEngine::with_test_lifeline`). It joins the lifeline's PID namespace, so the kernel kills it when the
    /// lifeline ends, unless the warm pool is on: recycling a container kills every process but its PID 1, which
    /// would end the lifeline. Not isolation; never set it in production.
    #[arg(long, env = trogon_sandbox_providers::TEST_LIFELINE_CONTAINER_ENV, hide = true)]
    test_lifeline_container: Option<String>,

    /// Test harness only: label the containers with the lifeline and leave them PID namespaces of their own.
    #[arg(
        long,
        env = trogon_sandbox_providers::TEST_LIFELINE_LABEL_ONLY_ENV,
        requires = "test_lifeline_container",
        hide = true
    )]
    test_lifeline_label_only: bool,

    #[arg(
        long,
        env = "SANDBOX_DOCKER_COMMAND_SUPERVISOR",
        help = "Static Linux supervisor for command custody. Strong custody requires actual Docker CapDrop=ALL and excludes privileged containers and ALL, SYS_PTRACE or SYS_ADMIN additions. Incompatible with --keep-default-capabilities. This option does not advertise cancellation support"
    )]
    command_supervisor: Option<PathBuf>,

    #[arg(
        long,
        env = "SANDBOX_BROWSER_IMAGE",
        help = "Preloaded registry image with an explicit tag or digest. Browser support is advertised only after an offline Chromium screenshot and Node 22.7+ probe. Browser requests must name this exact image; launches use its verified immutable Docker image ID"
    )]
    browser_image: Option<String>,

    #[arg(long, env = "SANDBOX_EGRESS_PROXY_IMAGE")]
    egress_proxy_image: String,

    #[arg(long, env = "SANDBOX_MAX_CONCURRENT_LEASES", default_value_t = 4)]
    max_concurrent_leases: u32,

    #[arg(long, env = "SANDBOX_SNAPSHOT_REGISTRY", default_value = "127.0.0.1:5000")]
    snapshot_registry: String,

    #[arg(long, env = "SANDBOX_OCI_INSECURE_REGISTRIES", value_delimiter = ',')]
    oci_insecure_registries: Vec<String>,

    #[arg(
        long,
        env = "SANDBOX_COSIGN_PUBLIC_KEY",
        help = "PEM path for Cosign snapshot verification (required when restoring signed snapshots)"
    )]
    cosign_public_key: Option<std::path::PathBuf>,

    #[arg(
        long,
        env = "SANDBOX_CHECKPOINT_KEY_FILE",
        help = "File holding a 32-byte hex key (for example from `openssl rand -hex 32`) that encrypts every live checkpoint this worker pushes and opens the ones it restores. Workers that restore each other's checkpoints need the same key. Keep the file at mode 0600. Unset: checkpoints are pushed unencrypted"
    )]
    checkpoint_key_file: Option<std::path::PathBuf>,

    #[arg(
        long = "checkpoint-decrypt-key-file",
        env = "SANDBOX_CHECKPOINT_DECRYPT_KEY_FILES",
        value_delimiter = ',',
        help = "Further key files that only open checkpoints, such as the key in use before a rotation. Repeat the flag, or separate paths with commas"
    )]
    checkpoint_decrypt_key_files: Vec<std::path::PathBuf>,

    #[arg(
        long,
        env = "SANDBOX_REQUIRE_ENCRYPTED_CHECKPOINTS",
        default_value_t = false,
        help = "Refuse to restore a checkpoint that is not encrypted. Turn it on once no unencrypted checkpoints remain in use"
    )]
    require_encrypted_checkpoints: bool,

    #[arg(long, env = "SANDBOX_VOLUME_S3_REGION", default_value = "us-east-1")]
    volume_s3_region: String,

    #[arg(long, env = "SANDBOX_VOLUME_S3_ENDPOINT")]
    volume_s3_endpoint: Option<String>,

    #[arg(long, env = "SANDBOX_DIGEST_CACHE_SIZE", default_value_t = 32)]
    digest_cache_size: usize,

    #[arg(long, env = "SANDBOX_WARM_POOL_ENABLED", default_value_t = true)]
    warm_pool_enabled: bool,

    #[arg(long, env = "SANDBOX_WARM_POOL_MAX_PER_DIGEST", default_value_t = 3)]
    warm_pool_max_per_digest: usize,

    #[arg(long, env = "SANDBOX_WARM_POOL_MAX_TOTAL", default_value_t = 16)]
    warm_pool_max_total: usize,

    #[arg(long, env = "SANDBOX_WARM_POOL_MAX_IDLE_SECONDS", default_value_t = 600)]
    warm_pool_max_idle_seconds: u64,

    /// Process and thread ceiling per sandbox container. 0 disables the limit.
    #[arg(long, env = "SANDBOX_DOCKER_PIDS_LIMIT", default_value_t = 4096)]
    pids_limit: i64,

    /// Keep Docker's default capability set instead of dropping all but a small allowlist.
    #[arg(long, env = "SANDBOX_DOCKER_KEEP_DEFAULT_CAPABILITIES", default_value_t = false)]
    keep_default_capabilities: bool,

    /// Allow setuid binaries to gain privileges inside sandboxes.
    #[arg(long, env = "SANDBOX_DOCKER_ALLOW_NEW_PRIVILEGES", default_value_t = false)]
    allow_new_privileges: bool,

    /// Mount the container root filesystem read-only (writable tmpfs at /tmp and /run).
    #[arg(long, env = "SANDBOX_DOCKER_READONLY_ROOTFS", default_value_t = false)]
    readonly_rootfs: bool,

    /// Allow containers to use swap beyond their memory limit.
    #[arg(long, env = "SANDBOX_DOCKER_ALLOW_SWAP", default_value_t = false)]
    allow_swap: bool,

    /// OCI runtime for sandbox containers, for example `runsc` or `kata`.
    #[arg(long, env = "SANDBOX_DOCKER_RUNTIME")]
    runtime: Option<String>,

    /// Size of /dev/shm in MiB.
    #[arg(long, env = "SANDBOX_DOCKER_SHM_MIB", default_value_t = 256)]
    shm_mib: u64,

    /// Largest vCPU count a lease may ask for. Defaults to the host's core
    /// count, because Docker refuses a container wanting more cores than exist.
    #[arg(long, env = "SANDBOX_DOCKER_MAX_VCPUS")]
    max_vcpus: Option<u32>,

    /// Largest per-lease disk quota in MiB. Unset means the worker claims no
    /// disk quota support. Set it only when the Docker storage driver accepts
    /// `--storage-opt size` (overlay2 on xfs with `pquota`, zfs, btrfs);
    /// otherwise container creation fails for every lease that asks for disk.
    #[arg(long, env = "SANDBOX_DOCKER_DISK_QUOTA_MAX_MIB")]
    disk_quota_max_mib: Option<u32>,

    /// User for workloads whose lease names none (for example `1000:1000`).
    #[arg(long, env = "SANDBOX_DOCKER_DEFAULT_USER")]
    default_user: Option<String>,

    #[command(flatten)]
    vault_binding: trogon_sandbox_docker_worker::vault_binding_args::VaultBindingArgs,

    #[command(flatten)]
    observability: trogon_sandbox_observability::ObservabilityArgs,
}

/// Whether `name` is set to `require` in the environment.
fn requires(env: &impl ReadEnv, name: &str) -> bool {
    env.var(name)
        .is_ok_and(|mode| mode.trim().eq_ignore_ascii_case("require"))
}

fn hardening_from_args(args: &Args) -> ContainerHardening {
    let mut hardening = ContainerHardening::secure();
    hardening.pids_limit = (args.pids_limit > 0).then_some(args.pids_limit);
    hardening.drop_all_capabilities = !args.keep_default_capabilities;
    hardening.no_new_privileges = !args.allow_new_privileges;
    hardening.readonly_rootfs = args.readonly_rootfs;
    hardening.disable_swap = !args.allow_swap;
    hardening.runtime = args.runtime.clone();
    hardening.shm_size_mib = (args.shm_mib > 0).then_some(args.shm_mib);
    if args.readonly_rootfs {
        hardening.tmpfs = ["/tmp", "/run"]
            .map(|path| (path.to_string(), "rw,nosuid,size=256m".to_string()))
            .to_vec();
    }
    hardening
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if args.cleanup_owned_containers {
        let owner = trogon_sandbox_docker_worker::owner_store::load_or_create(&args.state_dir)?;
        let engine = trogon_sandbox_providers::BollardEngine::connect()?;
        let provider = trogon_sandbox_providers::LocalDockerProvider::new(Arc::new(engine), args.egress_proxy_image)
            .with_owner(owner.owner.clone());
        provider
            .sweep_owned()
            .await
            .context("remove development worker containers")?;
        return Ok(());
    }
    let (_tracing, _registry) = trogon_sandbox_observability::bootstrap(
        "trogon-sandbox-docker-worker",
        trogon_sandbox_observability::DOCKER_WORKER,
        &args.observability,
    )?;

    let nats =
        trogon_sandbox_protocol::nats_connect::connect_persistent(&args.nats_url, args.nats_creds_file.as_deref())
            .await
            .with_context(|| format!("failed to connect to NATS at {}", args.nats_url))?;
    let js = jetstream::new(nats.clone());

    if requires(&SystemEnv, trogon_sandbox_protocol::ENV_VERIFY_MODE)
        && requires(&SystemEnv, trogon_sandbox_protocol::ENV_FENCE_EPOCH)
    {
        std::fs::create_dir_all(&args.state_dir)?;
        #[cfg(unix)]
        {
            std::fs::set_permissions(&args.state_dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    trogon_sandbox_protocol::register_state_dir(&args.state_dir);
    let (owner, _owner_lock) = match args.owner.clone() {
        Some(owner) => (owner, None),
        None => {
            let persisted = trogon_sandbox_docker_worker::owner_store::load_or_create(&args.state_dir)
                .with_context(|| format!("load worker owner from {}", args.state_dir.display()))?;
            (persisted.owner.clone(), Some(persisted))
        }
    };
    let dispatch_ledger = if trogon_sandbox_protocol::global_verifier()
        .fresh_command_launch_fence()
        .is_ok()
    {
        Some(Arc::new(trogon_sandbox_protocol::AttemptLedger::open(
            args.state_dir.join("dispatch.sqlite"),
            ProviderKind::LocalDocker,
            None,
        )?))
    } else {
        None
    };
    let owner_digest: String = Sha256::digest(owner.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let checkpoint_mount_root = args.state_dir.join(format!("checkpoint-network-{owner_digest}"));
    let mut engine =
        trogon_sandbox_providers::BollardEngine::connect()?.with_checkpoint_mount_root(checkpoint_mount_root.clone());
    if let Some(lifeline) = args.test_lifeline_container.clone() {
        let tie = if args.warm_pool_enabled || args.test_lifeline_label_only {
            trogon_sandbox_providers::LifelineTie::LabelOnly
        } else {
            trogon_sandbox_providers::LifelineTie::SharedPidNamespace
        };
        engine = engine.with_test_lifeline(lifeline, tie);
    }
    let cpu_limit = engine
        .enforces_cpu_limit()
        .await
        .context("probe whether the container engine can set a CPU limit")?;
    if !cpu_limit {
        warn!(
            "the container engine cannot set a CPU limit (no CPU CFS scheduler or cgroup cpu controller): \
             containers run without one, vcpu_millis is not advertised, and leases that ask for it are refused"
        );
    }
    let guest = engine.guest().await.context("read the container engine's platform")?;
    if guest.is_none() {
        warn!(
            "the container engine does not report linux/arm64 or linux/amd64: no guest platform is advertised, and \
             leases that name one are not placed here"
        );
    }
    let mut inner =
        trogon_sandbox_providers::LocalDockerProvider::new(Arc::new(engine), args.egress_proxy_image.clone())
            .with_owner(owner.clone())
            .with_violation_nats_url(args.nats_url.clone())
            .with_hardening(hardening_from_args(&args))
            .with_default_user(args.default_user.clone());
    if let Some(vault_binding) = args.vault_binding.sidecar_config(&SystemEnv)? {
        info!("the egress sidecar answers vault runtime bindings");
        inner = inner.with_vault_binding(vault_binding);
    }

    let runtime_docker = bollard::Docker::connect_with_defaults()?;
    #[cfg(unix)]
    let workspace_slots = match (&args.workspace_slots_config, &args.workspace_slots_tenant) {
        (Some(config), Some(tenant)) => {
            anyhow::ensure!(
                args.owner.is_none(),
                "Docker workspace slots require the locked owner from --state-dir"
            );
            let local_socket = match SystemEnv.var("DOCKER_HOST") {
                Ok(host) => host.starts_with("unix://"),
                Err(std::env::VarError::NotPresent) => true,
                Err(error) => return Err(error.into()),
            };
            anyhow::ensure!(local_socket, "Docker workspace slots require a local Unix socket");
            let ledger = dispatch_ledger
                .as_ref()
                .context("Docker workspace slots require targeted dispatch")?;
            Some(
                trogon_sandbox_docker_worker::workspace_slots::WorkspaceSlots::open(
                    config,
                    &args.state_dir,
                    tenant.clone(),
                    owner.clone(),
                    ledger.worker_id().clone(),
                    &runtime_docker,
                )
                .await?
                .with_shared_objects(args.workspace_slots_shared_objects),
            )
        }
        _ => None,
    };

    let removed = inner
        .sweep_owned()
        .await
        .context("remove containers left by a previous run")?;
    info!(removed, "removed containers left by a previous run");
    // The owner sweep has removed every previous restore that referenced these mounts.
    if let Err(error) = std::fs::remove_dir_all(&checkpoint_mount_root)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        warn!(%error, "could not reclaim previous checkpoint network files");
    }
    let runtime_removed = adapter::command_runtime::CommandRuntime::sweep_owned(&runtime_docker, &owner).await?;
    info!(
        runtime_removed,
        "removed unused command runtime artifacts from a previous run"
    );
    let command_runtime = args
        .command_supervisor
        .as_ref()
        .map(|path| adapter::command_runtime::CommandRuntime::load(path, owner.clone()))
        .transpose()?;

    let browser_support = if let Some(image) = args.browser_image.as_deref() {
        let runtime = browser::runtime::DockerBrowserProbeRuntime::new(&inner)?;
        Some(
            browser::verify_browser(
                &runtime,
                trogon_sandbox_contract::OciImageRef::parse_unqualified(image),
                inner.hardening(),
            )
            .await
            .context("verify configured browser image")?,
        )
    } else {
        None
    };

    let mut insecure = args.oci_insecure_registries;
    if !insecure.iter().any(|r| r == &args.snapshot_registry) {
        insecure.push(args.snapshot_registry.clone());
    }
    let oci_client = adapter::build_oci_client(
        insecure
            .iter()
            .map(RegistryHost::new)
            .collect::<Result<Vec<_>, _>>()
            .context("parse insecure registry host")?,
    )
    .context("open the OCI client")?;
    let cosign_verifier = args
        .cosign_public_key
        .as_ref()
        .map(|path| CosignVerifier::from_pem_path(path).map(|v| v.with_insecure_registries(insecure.clone())))
        .transpose()
        .context("load cosign public key")?;
    let digest_cache = Arc::new(digest_cache::DigestCache::new(args.digest_cache_size));
    let worker_id = match dispatch_ledger.as_ref() {
        Some(ledger) => ledger.worker_id().clone(),
        None => WorkerId::new(uuid::Uuid::new_v4().simple().to_string())?,
    };

    let warm_pool_config = warm_pool::WarmPoolConfig {
        enabled: args.warm_pool_enabled,
        max_pool_size_per_digest: args.warm_pool_max_per_digest,
        max_total_warm: args.warm_pool_max_total,
        max_idle_seconds: args.warm_pool_max_idle_seconds,
    };

    let mut provider = adapter::DockerWorkerProvider::new(
        inner,
        args.image,
        js.clone(),
        args.nats_url.clone(),
        worker_id.to_string(),
        oci_client,
        args.snapshot_registry,
        cosign_verifier,
        Arc::clone(&digest_cache),
        Some(VolumeRegion::new(&args.volume_s3_region).context("parse the S3 volume region")?),
        args.volume_s3_endpoint
            .as_deref()
            .map(VolumeEndpoint::new)
            .transpose()
            .context("parse the S3 volume endpoint")?,
        warm_pool_config,
    )?
    .with_browser_support(browser_support)
    .with_nats_creds_file(args.nats_creds_file.clone())
    .with_resources(resources(
        args.max_vcpus
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| n.get() as u32)),
        args.disk_quota_max_mib,
        cpu_limit,
    ))
    .with_guest(guest);
    provider.scope_checkpoint_images(owner_digest.clone());
    let checkpoint_key = args
        .checkpoint_key_file
        .as_deref()
        .map(CheckpointKey::load)
        .transpose()?;
    let decrypt_keys = args
        .checkpoint_decrypt_key_files
        .iter()
        .map(|path| CheckpointKey::load(path))
        .collect::<Result<Vec<_>, _>>()?;
    match &checkpoint_key {
        Some(key) => info!(key_id = key.id(), "live checkpoints are encrypted"),
        None => warn!("no --checkpoint-key-file; live checkpoints, which hold sandbox memory, are pushed unencrypted"),
    }
    provider.set_checkpoint_keys(CheckpointKeys::new(
        checkpoint_key,
        decrypt_keys,
        if args.require_encrypted_checkpoints {
            CheckpointPolicy::RequireEncrypted
        } else {
            CheckpointPolicy::AllowPlaintext
        },
    )?);
    // The owner sweep above removed every container restored from these images.
    match provider.sweep_checkpoint_images().await {
        Ok(removed) => info!(removed, "removed checkpoint images left by a previous run"),
        Err(error) => warn!(error = %format!("{error:#}"), "could not sweep checkpoint images"),
    }
    if let Some(ledger) = dispatch_ledger {
        provider = provider.with_dispatch_ledger(ledger)?;
    }
    #[cfg(unix)]
    if let Some(slots) = workspace_slots {
        provider = provider.with_workspace_slots(slots);
        provider.reconcile_workspace_slots(true).await?;
    }
    if let Some(runtime) = command_runtime {
        provider = provider.with_command_runtime(runtime);
    }
    if args.persist_rollback_state {
        let store = trogon_sandbox_docker_worker::rollback_state::RollbackStateStore::open(
            &args.state_dir,
            Duration::from_secs(args.rollback_state_retention_secs),
        )
        .with_context(|| format!("open rollback state in {}", args.state_dir.display()))?;
        provider = provider.with_rollback_state(store);
    }
    let provider = Arc::new(provider.with_lease_limit(args.max_concurrent_leases));

    // The probe takes about a second on rootless Podman, and nothing else waits on it: the heartbeat reports the
    // result, and a live fork is refused until it passes.
    drop(provider.spawn_live_checkpoint_probe());

    let provider_trait: Arc<dyn trogon_sandbox_protocol::Provider> =
        Arc::clone(&provider) as Arc<dyn trogon_sandbox_protocol::Provider>;

    let cancel = CancellationToken::new();
    let cancel_clone = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel_clone.cancel();
        }
    });
    let health = args.observability.health();
    health.started_with_nats(&nats);
    health.shutdown_when(cancel.clone().cancelled_owned());

    spawn_heartbeat_task(
        nats.clone(),
        worker_id.clone(),
        args.max_concurrent_leases,
        Arc::clone(&provider),
        cancel.clone(),
    );

    spawn_warm_pool_sweeper(Arc::clone(&provider), cancel.clone());
    spawn_warm_pool_refiller(Arc::clone(&provider), cancel.clone());
    #[cfg(unix)]
    if args.workspace_slots_config.is_some() {
        let slot_provider = Arc::clone(&provider);
        let slot_cancel = cancel.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {
                    () = slot_cancel.cancelled() => break,
                    _ = interval.tick() => {
                        if let Err(error) = slot_provider.reconcile_workspace_slots(false).await {
                            warn!(%error, "Docker workspace slot reconciliation remains pending");
                        }
                    }
                }
            }
        });
    }

    info!("trogon-sandbox-docker-worker starting");
    let cleanup_provider = Arc::clone(&provider);
    let result = worker::run(nats, js, provider_trait, provider, worker_id.to_string(), cancel).await;
    if let Err(error) = cleanup_provider.shutdown_command_runtime().await {
        warn!(error = %error, "command runtime cleanup requires the next owned-container sweep");
    }
    result
}

#[cfg(test)]
mod main_tests;
