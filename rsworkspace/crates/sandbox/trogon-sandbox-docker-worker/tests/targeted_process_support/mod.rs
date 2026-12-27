// Shared by several test binaries, and each one uses only part of it.
#![allow(dead_code, reason = "shared test support; every binary uses a different subset")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::io::Read;
use std::num::NonZeroU32;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, ensure};
use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use bollard::query_parameters::ListContainersOptionsBuilder;
use serde::Deserialize;
use trogon_nats::test_support::{ConfigFileTestServer, kill_then_remove};
use trogon_sandbox_contract::{
    BootMode, DispatchTarget, LeaseId, LeaseRequest, LeaseRequestKey, NetworkPolicy, OciImageRef,
    ProviderDispatchPayload, ProviderKind, SandboxImage, SandboxSpec, SandboxSpecParts, SandboxTags, TenantId,
    WorkspaceSource,
};
use trogon_sandbox_protocol::DispatchSigner;
use trogon_sandbox_providers::{
    LifelineTie, TEST_LIFELINE_LABEL_ONLY_ENV, in_unknown_state, is_missing_container, is_removal_in_progress,
};

/// How long a freshly started worker may take to publish its first heartbeat. The worker probes
/// live checkpoint support against the Docker daemon before it serves, so the budget covers a
/// container create, start and restore on a busy daemon.
pub const WORKER_READY_TIMEOUT: Duration = Duration::from_secs(90);

/// How long one container-engine call may take while other tests remove containers. Podman removes containers one at
/// a time, about 0.85 s each (measured on a shared bench box: 12 concurrent `rm -f` finish after 1.8 s to 10 s), and an
/// inspect of a container queued for removal blocks until its turn. The 4-test group cap and any parallel run set how
/// deep that queue gets, so a bound below the queue turns a slow removal into a failure.
pub const ENGINE_CALL_LIMIT: Duration = Duration::from_secs(30);

/// How long a container may take to disappear after a cleanup answered. The worker finishes removing inside the broker's
/// reply window and then keeps waiting in the background, so the test allows twice that window.
pub const ABSENCE_LIMIT: Duration = Duration::from_secs(60);

/// The reply window the broker gives a worker's targeted cleanup. A worker may use all of it, so a shorter test
/// deadline fails a cleanup the product still counts as on time.
pub const CLEANUP_REPLY_LIMIT: Duration = trogon_sandbox_protocol::WORKER_CLEANUP_REPLY_TIMEOUT;

/// How long a worker may take to answer a dispatch that creates a container. The broker allows 600 s by default;
/// creating one behind a queue of removals takes seconds, so a minute separates a slow engine from a stuck worker.
pub const DISPATCH_REPLY_LIMIT: Duration = Duration::from_secs(60);

pub const IMAGE: &str = "docker.io/library/node:22-bookworm-slim";
const OWNER_LABEL: &str = "sandbox.trogon.live/owner";
const LEASE_LABEL: &str = "sandbox.trogon.live/lease-id";
const ROLE_LABEL: &str = "sandbox.trogon.live/role";
/// The worker runs its live checkpoint probe after it starts serving, so a probe container can exist while a test
/// counts native allocations. It is not an allocation.
const PROBE_ROLE: &str = "checkpoint-probe";

fn format_container_listing(containers: &[ContainerSummary]) -> String {
    containers
        .iter()
        .map(|container| {
            let labels = container.labels.as_ref();
            format!(
                "id={:?} state={:?} status={:?} names={:?} role={:?} lease={:?} owner={:?}",
                container.id,
                container.state,
                container.status,
                container.names,
                labels.and_then(|labels| labels.get(ROLE_LABEL)),
                labels.and_then(|labels| labels.get(LEASE_LABEL)),
                labels.and_then(|labels| labels.get(OWNER_LABEL)),
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// A fresh identifier in the ULID shape.
pub fn fresh_id() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut bits = uuid::Uuid::now_v7().as_u128();
    let mut text = [b'0'; 26];
    for slot in text.iter_mut().rev() {
        *slot = ALPHABET[(bits & 0x1f) as usize];
        bits >>= 5;
    }
    text.iter().map(|byte| char::from(*byte)).collect()
}

/// The lease request every targeted fixture sends: bare boot, `/tmp`, deny-all network, persistent.
pub fn lease_request(
    tenant: &str,
    lease: &LeaseId,
    image: SandboxImage,
    vcpu_millis: Option<u32>,
) -> anyhow::Result<LeaseRequest> {
    let spec = SandboxSpec::new(SandboxSpecParts {
        image,
        workspace: WorkspaceSource::empty(),
        env: BTreeMap::new(),
        cpu_seconds: NonZeroU32::MIN,
        memory_mib: NonZeroU32::new(256).context("memory")?,
        snapshot_out: None,
        network_policy: Some(NetworkPolicy::DenyAll),
        mounts: vec![],
        drives: vec![],
        exposed_ports: vec![],
        boot_mode: BootMode::Bare,
        working_dir: Some("/tmp".into()),
        user: None,
        privileged: Default::default(),
        wasi_capabilities: None,
        fs_policy: None,
        secret_bindings: Default::default(),
        vault_binding: None,
        platform: Default::default(),
        idle_timeout_seconds: None,
        no_ttl: Default::default(),
        idle_policy: None,
        vcpu_millis,
        disk_mib: None,
        retention: Default::default(),
    })?;
    Ok(LeaseRequest {
        operation_id: None,
        tenant: TenantId::new(tenant)?,
        provider_pref: vec![ProviderKind::LocalDocker],
        spec,
        ttl_seconds: 300,
        idempotency_key: LeaseRequestKey::new(lease.as_str())?,
        isolation_tier: None,
        host_imports: vec![],
        required_capabilities: None,
        prewarm: Default::default(),
        tags: SandboxTags::default(),
        name: None,
        persistent: Default::default(),
        native: None,
        region: None,
        fallback_regions: vec![],
    })
}

/// The registry image reference of the fixture image.
pub fn registry_image() -> SandboxImage {
    SandboxImage::Registry {
        reference: OciImageRef::parse_unqualified(IMAGE),
        pull_secret: None,
    }
}

/// A dispatch payload for `lease`, optionally addressed to `target`.
pub fn dispatch_payload(
    tenant: &str,
    lease: &LeaseId,
    image: SandboxImage,
    vcpu_millis: Option<u32>,
    target: Option<DispatchTarget>,
) -> anyhow::Result<ProviderDispatchPayload> {
    Ok(ProviderDispatchPayload {
        lease_id: lease.clone(),
        request: lease_request(tenant, lease, image, vcpu_millis)?,
        correlation_id: None,
        resolved_drives: vec![],
        target,
    })
}

pub struct Process(Option<Child>);

impl Process {
    pub fn is_alive(&mut self) -> anyhow::Result<bool> {
        Ok(self.0.as_mut().context("owned process stopped")?.try_wait()?.is_none())
    }

    pub fn stop(&mut self) -> anyhow::Result<()> {
        if let Some(mut child) = self.0.take() {
            if child.try_wait()?.is_none() {
                child.kill()?;
            }
            child.wait()?;
        }
        Ok(())
    }

    pub async fn stop_gracefully(&mut self) -> anyhow::Result<()> {
        let Some(child) = self.0.as_mut() else {
            return Ok(());
        };
        if child.try_wait()?.is_none() {
            ensure!(
                Command::new("kill")
                    .args(["-INT", &child.id().to_string()])
                    .status()?
                    .success(),
                "could not interrupt the exact owned worker"
            );
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    if child.try_wait()?.is_some() {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .context("exact owned worker did not stop gracefully")??;
        }
        self.0.take();
        Ok(())
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// JetStream, the 64 KiB payload cap the worker's replies must fit, and the monitoring endpoint whose `/subsz` shows
/// which queue groups the worker subscribed with.
const NATS_CONFIG: &str = "http: 8222\nmax_payload: 65536\njetstream {}\n";

pub struct Nats {
    _server: ConfigFileTestServer,
    pub url: String,
    monitor: String,
    pub client: async_nats::Client,
    /// The container the test process is tied to; workers started with this server put their containers in its PID
    /// namespace, so a killed run takes them along.
    pub lifeline: &'static str,
}

#[derive(Deserialize)]
pub struct Subscription {
    pub subject: String,
    pub cid: u64,
    #[serde(default)]
    pub qgroup: Option<String>,
}

impl Nats {
    pub async fn start() -> anyhow::Result<Self> {
        let server = ConfigFileTestServer::start(NATS_CONFIG, &[]).await;
        let url = format!("nats://{}", server.address());
        let monitor = format!("http://{}", server.monitoring_address().await);
        let client = async_nats::connect(url.as_str()).await?;
        async_nats::jetstream::new(client.clone()).query_account().await?;
        Ok(Self {
            _server: server,
            url,
            monitor,
            client,
            lifeline: trogon_nats::test_support::process_lifeline().await,
        })
    }

    pub async fn subscriptions(&self, subject: &str) -> anyhow::Result<Vec<Subscription>> {
        #[derive(Deserialize)]
        struct Subscriptions {
            #[serde(default)]
            subscriptions_list: Vec<Subscription>,
        }
        let bytes = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()?
            .get(format!("{}/subsz", self.monitor.trim_end_matches('/')))
            .query(&[("subs", "true"), ("test", subject)])
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        Ok(serde_json::from_slice::<Subscriptions>(&bytes)?.subscriptions_list)
    }
}

/// Runs one named step of a test within `limit`. A timeout or an error names the step, so a failing run says which
/// wait it was in; a bare `deadline has elapsed` does not.
pub async fn bounded<T, E>(step: &str, limit: Duration, work: impl Future<Output = Result<T, E>>) -> anyhow::Result<T>
where
    E: Into<anyhow::Error>,
{
    match tokio::time::timeout(limit, work).await {
        Ok(result) => result.map_err(Into::into).with_context(|| format!("{step} failed")),
        Err(_) => anyhow::bail!("{step} did not finish within {limit:?}"),
    }
}

/// Runs one engine call, and asks again while the engine reports a container in a state bollard does not know, as
/// Podman does while it stops one.
async fn settled<T, F>(step: &str, ask: impl Fn() -> F) -> anyhow::Result<T>
where
    F: Future<Output = Result<T, bollard::errors::Error>>,
{
    let deadline = tokio::time::Instant::now() + ABSENCE_LIMIT;
    loop {
        match bounded(step, ENGINE_CALL_LIMIT, ask()).await {
            Err(error)
                if error.downcast_ref().is_some_and(in_unknown_state) && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            reply => return reply,
        }
    }
}

/// Waits for the first heartbeat of the worker `who` for [`WORKER_READY_TIMEOUT`], and names that worker if none comes.
pub async fn first_heartbeat(
    subscription: &mut async_nats::Subscriber,
    who: &str,
) -> anyhow::Result<async_nats::Message> {
    tokio::time::timeout(WORKER_READY_TIMEOUT, futures::StreamExt::next(subscription))
        .await
        .with_context(|| format!("{who} published no heartbeat within {WORKER_READY_TIMEOUT:?}"))?
        .with_context(|| format!("{who} heartbeat subscription ended"))
}

impl Nats {
    /// Sends one request and waits at most `limit` for its reply. A failure names the step, the subject, how long
    /// the request waited and its limit, so a slow worker is told apart from one that never answered.
    pub async fn request(
        &self,
        step: &str,
        subject: impl Into<String>,
        headers: Option<async_nats::HeaderMap>,
        payload: Vec<u8>,
        limit: Duration,
    ) -> anyhow::Result<async_nats::Message> {
        let subject = subject.into();
        let mut request = async_nats::Request::new().payload(payload.into()).timeout(Some(limit));
        if let Some(headers) = headers {
            request = request.headers(headers);
        }
        let started = Instant::now();
        self.client
            .send_request(subject.clone(), request)
            .await
            .with_context(|| {
                format!(
                    "{step}: request on {subject} failed after {:?} (limit {limit:?})",
                    started.elapsed()
                )
            })
    }
}

/// The errors a test turned into a `false` verdict. A test that reports several verdicts at the end keeps each
/// failed step's error here, so the final failure names what went wrong and not only which verdict was false.
#[derive(Default)]
pub struct Observed(Vec<String>);

impl Observed {
    /// Whether `result` succeeded; a failure is kept under `step`.
    pub fn ok<T>(&mut self, step: &str, result: anyhow::Result<T>) -> bool {
        match result {
            Ok(_) => true,
            Err(error) => {
                self.0.push(format!("{step}: {error:#}"));
                false
            }
        }
    }

    /// The kept errors, one per line, ready to append to a failure message.
    pub fn report(&self) -> String {
        if self.0.is_empty() {
            "no step reported an error".to_owned()
        } else {
            self.0.join("\n")
        }
    }
}

pub fn signer() -> anyhow::Result<DispatchSigner> {
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(DispatchSigner::new("docker-process-intake", bytes))
}

pub fn worker(nats: &Nats, state: &Path, owner: &str, signer: &DispatchSigner) -> anyhow::Result<Process> {
    worker_with_supervisor(nats, state, owner, signer, None)
}

pub fn worker_with_supervisor(
    nats: &Nats,
    state: &Path,
    owner: &str,
    signer: &DispatchSigner,
    supervisor: Option<&Path>,
) -> anyhow::Result<Process> {
    configured_worker(nats, state, owner, signer, supervisor, None, WorkerShape::TARGETED)
}

/// A worker on the repository's default verification configuration (warn verification and warn epochs), whose
/// heartbeat therefore advertises legacy dispatch and never receives a targeted assignment from the broker.
pub fn warn_worker_with_supervisor(
    nats: &Nats,
    state: &Path,
    owner: &str,
    signer: &DispatchSigner,
    supervisor: Option<&Path>,
) -> anyhow::Result<Process> {
    configured_worker(nats, state, owner, signer, supervisor, None, WorkerShape::WARN)
}

#[derive(Clone, Copy)]
struct VerificationModes {
    verify: &'static str,
    epoch: &'static str,
}

impl VerificationModes {
    const REQUIRE: Self = Self {
        verify: "require",
        epoch: "require",
    };
    const WARN: Self = Self {
        verify: "warn",
        epoch: "warn",
    };
}

/// The lifeline tie and verification modes a test worker runs with.
#[derive(Clone, Copy)]
struct WorkerShape {
    tie: LifelineTie,
    modes: VerificationModes,
}

impl WorkerShape {
    const TARGETED: Self = Self {
        tie: LifelineTie::SharedPidNamespace,
        modes: VerificationModes::REQUIRE,
    };
    const WARN: Self = Self {
        tie: LifelineTie::SharedPidNamespace,
        modes: VerificationModes::WARN,
    };
    const OWN_PID_NAMESPACES: Self = Self {
        tie: LifelineTie::LabelOnly,
        modes: VerificationModes::REQUIRE,
    };
}

/// A worker whose containers have PID namespaces of their own, as in production. A test that ends a lease with a
/// terminal open needs this: see [`TEST_LIFELINE_LABEL_ONLY_ENV`].
pub fn worker_with_own_pid_namespaces(
    nats: &Nats,
    state: &Path,
    owner: &str,
    signer: &DispatchSigner,
) -> anyhow::Result<Process> {
    configured_worker(nats, state, owner, signer, None, None, WorkerShape::OWN_PID_NAMESPACES)
}

/// A supervised worker whose containers have PID namespaces of their own, as in production. The trusted observer
/// reads the workload root through its PID 1, which is only the workload init in its own PID namespace.
pub fn worker_with_supervisor_and_own_pid_namespaces(
    nats: &Nats,
    state: &Path,
    owner: &str,
    signer: &DispatchSigner,
    supervisor: Option<&Path>,
) -> anyhow::Result<Process> {
    configured_worker(
        nats,
        state,
        owner,
        signer,
        supervisor,
        None,
        WorkerShape::OWN_PID_NAMESPACES,
    )
}

pub fn worker_with_registry(
    nats: &Nats,
    state: &Path,
    owner: &str,
    signer: &DispatchSigner,
    registry: &str,
) -> anyhow::Result<Process> {
    configured_worker(nats, state, owner, signer, None, Some(registry), WorkerShape::TARGETED)
}

fn configured_worker(
    nats: &Nats,
    state: &Path,
    owner: &str,
    signer: &DispatchSigner,
    supervisor: Option<&Path>,
    registry: Option<&str>,
    shape: WorkerShape,
) -> anyhow::Result<Process> {
    std::fs::create_dir(state)?;
    std::fs::set_permissions(state, std::fs::Permissions::from_mode(0o700))?;
    let mut command = Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-docker-worker"));
    command.env_clear();
    for name in [
        "PATH",
        "HOME",
        "TMPDIR",
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "DOCKER_CERT_PATH",
        "DOCKER_TLS_VERIFY",
        "XDG_RUNTIME_DIR",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ] {
        if let Some(value) = trogon_std::env::ReadEnv::var_os(&trogon_std::env::SystemEnv, name) {
            command.env(name, value);
        }
    }
    if let Some(supervisor) = supervisor {
        command.env("SANDBOX_DOCKER_COMMAND_SUPERVISOR", supervisor);
    }
    if let Some(registry) = registry {
        command.env("SANDBOX_SNAPSHOT_REGISTRY", registry);
        command.env("SANDBOX_OCI_INSECURE_REGISTRIES", registry);
    }
    let child = command
        .env("SANDBOX_NATS_URL", &nats.url)
        .env("SANDBOX_DOCKER_WORKER_OWNER", owner)
        .env(trogon_sandbox_providers::TEST_LIFELINE_CONTAINER_ENV, nats.lifeline)
        .env(
            TEST_LIFELINE_LABEL_ONLY_ENV,
            (shape.tie == LifelineTie::LabelOnly).to_string(),
        )
        .env("SANDBOX_DOCKER_STATE_DIR", state)
        .env("SANDBOX_IMAGE", IMAGE)
        .env("SANDBOX_EGRESS_PROXY_IMAGE", IMAGE)
        .env("SANDBOX_WARM_POOL_ENABLED", "false")
        .env("SANDBOX_METRICS_ADDR", "127.0.0.1:0")
        .env("SANDBOX_WORKER_AUTHORITY", "off")
        .env("SANDBOX_DISPATCH_VERIFY", shape.modes.verify)
        .env("SANDBOX_FENCE_EPOCH", shape.modes.epoch)
        .env("SANDBOX_DISPATCH_FENCE_FILE", state.join("dispatch-fence.jsonl"))
        .env(
            "SANDBOX_DISPATCH_PUBLIC_KEYS",
            format!("{}:{}", signer.key_id(), signer.public_key_b64()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to start the actual Docker worker binary")?;
    Ok(Process(Some(child)))
}

pub struct Native {
    docker: bollard::Docker,
    owner: String,
    leases: Vec<String>,
    ids: Vec<String>,
}

impl Native {
    pub async fn new(owner: String) -> anyhow::Result<Self> {
        let docker = bollard::Docker::connect_with_defaults()?;
        bounded("container engine ping", Duration::from_secs(5), docker.ping()).await?;
        bounded(
            "fixture image pull",
            Duration::from_secs(300),
            crate::image_support::ensure_image(&docker, IMAGE),
        )
        .await?;
        Ok(Self {
            docker,
            owner,
            leases: vec![],
            ids: vec![],
        })
    }

    pub fn register_lease(&mut self, lease: &str) {
        self.leases.push(lease.to_owned());
    }

    pub fn register_id(&mut self, id: &str) {
        if id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            eprintln!("targeted intake allocation ownership: owned_container_id={id}");
        }
        self.ids.push(id.to_owned());
    }

    pub async fn owned(&self) -> anyhow::Result<Vec<String>> {
        self.owned_where(|_| true).await
    }

    async fn owned_where(&self, wanted: impl Fn(&ContainerSummary) -> bool) -> anyhow::Result<Vec<String>> {
        self.owned_summaries(wanted)
            .await?
            .into_iter()
            .map(|container| container.id.context("owned container has no canonical ID"))
            .collect()
    }

    async fn owned_summaries(
        &self,
        wanted: impl Fn(&ContainerSummary) -> bool,
    ) -> anyhow::Result<Vec<ContainerSummary>> {
        let filters = HashMap::from([("label".to_owned(), vec![format!("{OWNER_LABEL}={}", self.owner)])]);
        let options = ListContainersOptionsBuilder::new().all(true).filters(&filters).build();
        let containers = settled("list owned containers", || {
            self.docker.list_containers(Some(options.clone()))
        })
        .await?;
        Ok(containers
            .into_iter()
            .filter(|container| {
                container
                    .labels
                    .as_ref()
                    .and_then(|labels| labels.get(ROLE_LABEL))
                    .map(String::as_str)
                    != Some(PROBE_ROLE)
                    && wanted(container)
            })
            .collect())
    }

    /// Waits for the owner's non-probe containers to be exactly `expected`, since a listing can briefly include a
    /// container the engine has already removed or omit one just created. If it does not settle, the error names
    /// every listed container and its ownership labels.
    pub async fn wait_owned_exactly(&self, expected: &[String], limit: Duration) -> anyhow::Result<()> {
        let wanted: BTreeSet<&str> = expected.iter().map(String::as_str).collect();
        let deadline = tokio::time::Instant::now() + limit;
        let mut last_listing: Vec<ContainerSummary> = Vec::new();
        loop {
            let containers = match tokio::time::timeout_at(deadline, self.owned_summaries(|_| true)).await {
                Ok(containers) => containers?,
                Err(_) => {
                    let listed: BTreeSet<&str> = last_listing
                        .iter()
                        .filter_map(|container| container.id.as_deref())
                        .collect();
                    anyhow::bail!(
                        "owned native listing did not settle to the exact expected set within {limit:?}: \
                         expected={expected:?} listed={listed:?} listing=[{}]",
                        format_container_listing(&last_listing),
                    );
                }
            };
            last_listing = containers.clone();
            let listed: BTreeSet<&str> = containers
                .iter()
                .filter_map(|container| container.id.as_deref())
                .collect();
            if listed == wanted {
                return Ok(());
            }
            if tokio::time::Instant::now() >= deadline {
                anyhow::bail!(
                    "owned native listing did not settle to the exact expected set within {limit:?}: \
                     expected={expected:?} listed={listed:?} listing=[{}]",
                    format_container_listing(&last_listing),
                );
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
        }
    }

    pub async fn running(&self, id: &str, lease: &str) -> anyhow::Result<()> {
        ensure!(
            id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "grant must carry a canonical actual Docker ID"
        );
        let inspected = bounded(
            &format!("inspect running container {id}"),
            ENGINE_CALL_LIMIT,
            self.docker.inspect_container(id, None),
        )
        .await?;
        ensure!(
            inspected.id.as_deref() == Some(id)
                && inspected.state.as_ref().and_then(|state| state.running) == Some(true)
                && inspected
                    .config
                    .as_ref()
                    .and_then(|config| config.labels.as_ref())
                    .is_some_and(|labels| labels.get(OWNER_LABEL) == Some(&self.owner)
                        && labels.get(LEASE_LABEL).is_some_and(|value| value == lease)),
            "grant is not its exact running owned native lease"
        );
        Ok(())
    }

    pub async fn absent(&self, id: &str) -> anyhow::Result<bool> {
        let inspected = tokio::time::timeout(ENGINE_CALL_LIMIT, self.docker.inspect_container(id, None))
            .await
            .with_context(|| {
                format!("inspect container {id} for absence did not finish within {ENGINE_CALL_LIMIT:?}")
            })?;
        match inspected {
            Err(error) if is_missing_container(&error, id) => Ok(true),
            Ok(_) => Ok(false),
            Err(error) if in_unknown_state(&error) || is_removal_in_progress(&error) => Ok(false),
            Err(error) => {
                Err(anyhow::Error::new(error).context("native absence inspection failed without an exact 404"))
            }
        }
    }

    pub async fn wait_absent(&self, id: &str) -> anyhow::Result<()> {
        bounded(
            &format!("product cleanup confirming exact native absence of {id}"),
            ABSENCE_LIMIT,
            async {
                loop {
                    if self.absent(id).await? {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            },
        )
        .await
    }

    /// Waits for the containers of an answered cleanup to disappear: it answers once they have stopped, with Docker
    /// still removing them. Docker lists a container it is removing as `dead`, although an inspect says `removing`.
    async fn wait_stopped_removed(&self) -> anyhow::Result<()> {
        // The states are picked here and not by the engine: Podman refuses a `dead` status filter, and a filtered
        // listing would leave out a container Podman is still stopping instead of waiting for it.
        let stopped = self
            .owned_where(|container| {
                matches!(
                    container.state,
                    Some(
                        ContainerSummaryStateEnum::EXITED
                            | ContainerSummaryStateEnum::REMOVING
                            | ContainerSummaryStateEnum::DEAD
                    )
                )
            })
            .await?;
        for id in stopped {
            self.wait_absent(&id).await?;
        }
        Ok(())
    }

    pub async fn finish(&mut self) -> anyhow::Result<bool> {
        if let Err(error) = self.wait_stopped_removed().await {
            eprintln!("targeted intake reconciliation: stopped containers remain: {error:#}");
        }
        let remaining = self.owned().await?;
        let mut fallback = false;
        for id in remaining {
            self.ids.push(id.clone());
            let inspected = match settled(
                &format!("inspect remaining container {id} during reconciliation"),
                || self.docker.inspect_container(&id, None),
            )
            .await
            {
                // The engine finished removing it after the listing.
                Err(error)
                    if error
                        .downcast_ref()
                        .is_some_and(|error| is_missing_container(error, &id)) =>
                {
                    continue;
                }
                inspected => inspected?,
            };
            fallback = true;
            let labels = inspected.config.as_ref().and_then(|config| config.labels.as_ref());
            ensure!(
                inspected.id.as_deref() == Some(id.as_str())
                    && labels.is_some_and(|labels| labels.get(OWNER_LABEL) == Some(&self.owner)
                        && labels.get(LEASE_LABEL).is_some_and(|lease| self.leases.contains(lease))),
                "fixture reconciliation refuses changed or unregistered native ownership: container={id} \
                 inspected_id={:?} owner_label={:?} expected_owner={:?} lease_label={:?} lease_registered={} \
                 state={:?} created={:?}",
                inspected.id,
                labels.and_then(|labels| labels.get(OWNER_LABEL)),
                self.owner,
                labels.and_then(|labels| labels.get(LEASE_LABEL)),
                labels
                    .and_then(|labels| labels.get(LEASE_LABEL))
                    .is_some_and(|lease| self.leases.contains(lease)),
                inspected.state.as_ref().and_then(|state| state.status),
                inspected.created,
            );
            eprintln!("targeted intake reconciliation ownership: owned_container_id={id}");
            let removed = bounded(
                &format!("force-remove container {id} during reconciliation"),
                ENGINE_CALL_LIMIT * 2,
                kill_then_remove(&self.docker, &id),
            )
            .await;
            match removed {
                // The kill makes the engine remove an auto-remove container by itself, and it may be done or still at it.
                Err(error)
                    if error
                        .downcast_ref()
                        .is_some_and(|error| is_missing_container(error, &id) || is_removal_in_progress(error)) =>
                {
                    self.wait_absent(&id).await?;
                }
                removed => removed?,
            }
        }
        self.ids.sort();
        self.ids.dedup();
        for id in &self.ids {
            ensure!(
                self.absent(id).await?,
                "exact owned native container absence remains unconfirmed"
            );
        }
        ensure!(
            self.owned().await?.is_empty(),
            "owned native assets remain after cleanup"
        );
        eprintln!(
            "targeted intake cleanup: exact_containers_absent=true owned_assets_empty=true fallback_used={fallback}"
        );
        Ok(fallback)
    }
}
