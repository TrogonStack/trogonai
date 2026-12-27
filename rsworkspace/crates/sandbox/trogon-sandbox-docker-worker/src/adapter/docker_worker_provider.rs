use super::*;

pub struct DockerWorkerProvider {
    pub(super) dispatch_ledger: Option<Arc<trogon_sandbox_protocol::AttemptLedger>>,
    #[cfg(unix)]
    pub(super) workspace_slots: Option<Arc<crate::workspace_slots::WorkspaceSlots>>,
    pub(super) intake_ready: AtomicBool,
    pub(super) intake_notify: tokio::sync::Notify,
    pub(super) command_runtime: Option<Arc<command_runtime::CommandRuntime>>,
    pub(super) command_custody: command_custody::Custody,
    pub(super) controlled_executions: Mutex<HashMap<ExecutionId, controlled::ControlledExecution>>,
    pub(super) authority_gates: std::sync::Mutex<HashMap<String, Weak<Mutex<()>>>>,
    pub(super) authority_paused: Mutex<HashSet<trogon_sandbox_protocol::HeldLease>>,
    pub(crate) terminals: Arc<crate::terminal::DockerTerminals>,
    pub inner: LocalDockerProvider,
    pub default_image: String,
    /// Whether the live checkpoint probe has passed. The probe runs after the worker starts serving, and the heartbeat
    /// task watches this so it advertises a change at once rather than on its next tick.
    pub(super) live_checkpoint: tokio::sync::watch::Sender<bool>,
    pub(super) checkpoint_images: crate::checkpoint::images::ImageLoads,
    pub(super) checkpoint_keys: Arc<crate::checkpoint::encryption::CheckpointKeys>,
    pub(super) browser_support: Option<crate::browser::BrowserSupport>,
    /// What this worker advertises, with the machine sizes it found at startup. A lease is refused against it.
    pub(super) profile: trogon_sandbox_contract::ProviderCapabilityProfile,
    pub js: jetstream::Context,
    /// Where a command started in a lease gets the runtime binding sentinels the lease's egress proxy serves.
    pub(crate) runtime_environment: Arc<dyn trogon_sandbox_protocol::RuntimeEnvironmentSource>,
    pub nats_url: String,
    /// Credentials file the lease-time registry login authenticates to NATS with, if any.
    pub nats_creds_file: Option<std::path::PathBuf>,
    pub worker_id: String,
    pub oci_client: OciClient,
    pub default_registry: String,
    pub cosign_verifier: Option<CosignVerifier>,
    pub digest_cache: Arc<DigestCache>,
    pub volume_region: Option<VolumeRegion>,
    pub volume_endpoint: Option<VolumeEndpoint>,
    pub(super) warm_pool: Arc<Mutex<WarmPool>>,
    /// Refills a release asked for, run by the warm-pool refiller task.
    pub(super) warm_pool_refills: warm_pool_refills::RefillQueue,
    /// Leases this worker holds or is allocating, against its lease limit.
    pub(super) lease_slots: lease_slots::LeaseSlots,
    pub(super) active: Arc<Mutex<HashMap<String, ActiveDockerLease>>>,
    /// Containers whose deliberate teardown is in progress. The exit watcher
    /// stops at the first poll that finds its container here, so a kill the
    /// worker asked for is not reported as a crash.
    pub(super) tearing_down: Arc<Mutex<HashSet<String>>>,
    pub(super) native_custody: Arc<Mutex<native_birth::Registry>>,
    /// Removal waits in flight, so each one allows for the removals ahead of it.
    pub(super) removals: removal_queue::RemovalQueue,
    pub(super) fuse_manager: Arc<FuseMountManager>,
    pub(super) fuse_handles: Arc<Mutex<HashMap<String, Vec<FuseMountHandle>>>>,
    pub(crate) warm_grab_count: Arc<AtomicU32>,
    pub(crate) cold_start_count: Arc<AtomicU32>,
    pub(super) docker: Docker,
    /// Tracks `session_id -> (lease_id, authorized_keys line)` for SSH sessions
    /// attached to this worker's containers, so detach can strip precisely the
    /// one line it added without disturbing other concurrent sessions on the
    /// same container.
    pub(super) ssh_sessions: Arc<Mutex<HashMap<String, (LeaseId, String)>>>,
    /// Tracks `execution_id -> ExecutionState` for detached commands started
    /// via [`Self::run_command_for_lease_detached`], so a later `poll_command`
    /// can retrieve the running/completed status. Entries are not evicted on
    /// completion, so repeated polls after completion keep returning the same
    /// output.
    pub(super) executions: Arc<Mutex<HashMap<ExecutionId, ExecutionState>>>,
    /// `execution_id -> ProcessMeta` for detached commands started with a
    /// [`ProcessSpec`]. Locked before `executions` when both are needed.
    pub(super) processes: Arc<Mutex<HashMap<ExecutionId, ProcessMeta>>>,
    /// Loopback forwards for ports opened after create, keyed by lease id
    /// then container port. Dropped on release.
    pub(super) port_forwards: Arc<Mutex<HashMap<String, HashMap<u16, crate::port_forward::PortForward>>>>,
    /// `execution_id -> StoredLaunch` for detached commands, so a restart
    /// reuses the original argv, cwd, env and process spec.
    pub(super) launches: Arc<Mutex<HashMap<ExecutionId, StoredLaunch>>>,
    /// Checkpoints and watches over each lease's container files, keyed by lease id.
    pub(super) tracking: Arc<trogon_sandbox_file_ops::Tracking>,
    pub(super) inotify_missing: Arc<crate::file_ops::InotifyMissing>,
    /// Live inotify feeds behind file watches, by watch id.
    pub(super) watch_feeds: Arc<crate::file_ops::feed::WatchFeeds>,
    /// Durable copy of each lease's request, for rollback after a restart.
    pub(super) rollback_state: RollbackStateStore,
}

impl DockerWorkerProvider {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        inner: LocalDockerProvider,
        default_image: String,
        js: jetstream::Context,
        nats_url: String,
        worker_id: String,
        oci_client: OciClient,
        default_registry: String,
        cosign_verifier: Option<CosignVerifier>,
        digest_cache: Arc<DigestCache>,
        volume_region: Option<VolumeRegion>,
        volume_endpoint: Option<VolumeEndpoint>,
        warm_pool_config: WarmPoolConfig,
    ) -> anyhow::Result<Self> {
        let fuse_config = FuseMountConfig {
            region: volume_region.clone(),
            endpoint: volume_endpoint.clone(),
            other_users: FuseOtherUsers::Allowed,
            ..FuseMountConfig::default()
        };
        let fuse_manager = Arc::new(FuseMountManager::new(fuse_config, FuseMetrics::new()?));
        let docker = Docker::connect_with_defaults()
            .context("connect to the Docker socket for exec, file and ssh operations")?;
        Ok(Self {
            dispatch_ledger: None,
            #[cfg(unix)]
            workspace_slots: None,
            intake_ready: AtomicBool::new(false),
            intake_notify: tokio::sync::Notify::new(),
            command_runtime: None,
            command_custody: command_custody::Custody::new(js.clone()),
            controlled_executions: Mutex::new(HashMap::new()),
            native_custody: Arc::new(Mutex::new(HashMap::new())),
            removals: removal_queue::RemovalQueue::default(),
            authority_gates: std::sync::Mutex::new(HashMap::new()),
            authority_paused: Mutex::new(HashSet::new()),
            terminals: Arc::new(crate::terminal::DockerTerminals::from_env(&trogon_std::env::SystemEnv)?),
            inner,
            default_image,
            browser_support: None,
            profile: crate::profile::PROFILE.clone(),
            live_checkpoint: tokio::sync::watch::Sender::new(false),
            checkpoint_images: Default::default(),
            checkpoint_keys: Default::default(),
            runtime_environment: Arc::new(trogon_sandbox_protocol::NatsRuntimeEnvironment::new(js.client())),
            js,
            nats_url,
            nats_creds_file: None,
            worker_id,
            oci_client,
            default_registry,
            cosign_verifier,
            digest_cache,
            volume_region,
            volume_endpoint,
            warm_pool: Arc::new(Mutex::new(WarmPool::new(warm_pool_config))),
            warm_pool_refills: warm_pool_refills::RefillQueue::default(),
            lease_slots: lease_slots::LeaseSlots::default(),
            active: Arc::new(Mutex::new(HashMap::new())),
            tearing_down: Arc::new(Mutex::new(HashSet::new())),
            fuse_manager,
            fuse_handles: Arc::new(Mutex::new(HashMap::new())),
            warm_grab_count: Arc::new(AtomicU32::new(0)),
            cold_start_count: Arc::new(AtomicU32::new(0)),
            docker,
            ssh_sessions: Arc::new(Mutex::new(HashMap::new())),
            executions: Arc::new(Mutex::new(HashMap::new())),
            processes: Arc::new(Mutex::new(HashMap::new())),
            port_forwards: Arc::new(Mutex::new(HashMap::new())),
            launches: Arc::new(Mutex::new(HashMap::new())),
            tracking: Arc::new(trogon_sandbox_file_ops::Tracking::new()),
            inotify_missing: Arc::default(),
            watch_feeds: Arc::default(),
            rollback_state: RollbackStateStore::disabled(),
        })
    }

    #[cfg(unix)]
    pub fn with_nats_creds_file(mut self, nats_creds_file: Option<std::path::PathBuf>) -> Self {
        self.nats_creds_file = nats_creds_file;
        self
    }

    /// Replaces where commands get runtime binding sentinels from, for a test that cannot run a proxy.
    pub fn with_runtime_environment(
        mut self,
        source: Arc<dyn trogon_sandbox_protocol::RuntimeEnvironmentSource>,
    ) -> Self {
        self.runtime_environment = source;
        self
    }

    pub fn with_workspace_slots(mut self, slots: crate::workspace_slots::WorkspaceSlots) -> Self {
        self.workspace_slots = Some(Arc::new(slots));
        self
    }

    #[cfg(unix)]
    pub async fn reconcile_workspace_slots(&self, after_startup_sweep: bool) -> anyhow::Result<()> {
        let Some(slots) = &self.workspace_slots else {
            return Ok(());
        };
        let ledger = self
            .dispatch_ledger()
            .context("Docker workspace slots require targeted dispatch")?;
        slots
            .reconcile(&self.docker, self.inner.engine().as_ref(), ledger, after_startup_sweep)
            .await
    }

    /// Scopes temporary checkpoint image tags to this worker's owner, so a later
    /// run can sweep the ones a crash left behind.
    /// Keys that seal checkpoints before they are pushed and open them on restore.
    pub fn set_checkpoint_keys(&mut self, keys: crate::checkpoint::encryption::CheckpointKeys) {
        self.checkpoint_keys = Arc::new(keys);
    }

    pub fn scope_checkpoint_images(&mut self, scope: String) {
        self.checkpoint_images = crate::checkpoint::images::ImageLoads::scoped(scope);
    }

    /// Removes temporary checkpoint image tags a previous run of this owner left
    /// behind. Call it after that run's containers have been removed.
    pub async fn sweep_checkpoint_images(&self) -> anyhow::Result<usize> {
        self.checkpoint_images.sweep(&self.docker).await
    }

    pub fn with_browser_support(mut self, support: Option<crate::browser::BrowserSupport>) -> Self {
        self.browser_support = support;
        self
    }

    /// Advertises `resources` and refuses any lease sized outside them.
    pub fn with_resources(mut self, resources: trogon_sandbox_contract::ResourceCapability) -> Self {
        self.profile.resources = resources;
        self
    }

    /// The machine sizes this worker advertises.
    pub fn resources(&self) -> trogon_sandbox_contract::ResourceCapability {
        self.profile.resources
    }

    /// Advertises the guest platform the container engine runs, if it is known.
    pub fn with_guest(mut self, guest: Option<trogon_sandbox_contract::GuestRuntime>) -> Self {
        self.profile.placement.guest = guest;
        self
    }

    /// The guest platform this worker advertises.
    pub fn guest(&self) -> Option<trogon_sandbox_contract::GuestRuntime> {
        self.profile.placement.guest
    }

    pub fn with_command_runtime(mut self, runtime: command_runtime::CommandRuntime) -> Self {
        self.command_runtime = Some(Arc::new(runtime));
        self
    }

    pub async fn shutdown_command_runtime(&self) -> anyhow::Result<()> {
        if let Some(runtime) = &self.command_runtime {
            runtime.shutdown(&self.docker).await?;
        }
        Ok(())
    }

    pub fn browser_support(&self) -> Option<&crate::browser::BrowserSupport> {
        self.browser_support.as_ref()
    }

    /// Keeps lease requests on disk so an in-place rollback still works after
    /// a worker restart. Without it the requests live in memory only.
    pub fn with_rollback_state(mut self, store: RollbackStateStore) -> Self {
        self.rollback_state = store;
        self
    }

    pub fn warm_pool(&self) -> Arc<Mutex<WarmPool>> {
        Arc::clone(&self.warm_pool)
    }

    pub fn warm_grab_count(&self) -> u32 {
        self.warm_grab_count.load(Ordering::Relaxed)
    }

    pub fn cold_start_count(&self) -> u32 {
        self.cold_start_count.load(Ordering::Relaxed)
    }

    pub fn cached_digests(&self) -> Vec<Digest> {
        let mut digests = self.digest_cache.digests();
        if let Ok(pool) = self.warm_pool.try_lock() {
            for digest in pool.warm_digests() {
                if !digests.contains(&digest) {
                    digests.push(digest);
                }
            }
        }
        digests
    }

    pub async fn warm_pool_population(&self) -> HashMap<Digest, u32> {
        self.warm_pool.lock().await.population()
    }
}
