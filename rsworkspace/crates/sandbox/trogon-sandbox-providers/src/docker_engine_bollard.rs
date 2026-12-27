//! Docker Engine API access via `bollard`.

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;
use bollard::container::{CreateCheckpointOptions, ListCheckpointsOptions};
use bollard::models::{ContainerConfig, ContainerCreateBody, ContainerStateStatusEnum, HostConfig, PortBinding};
use bollard::query_parameters::{
    CommitContainerOptionsBuilder, CreateContainerOptionsBuilder, CreateImageOptionsBuilder, InspectContainerOptions,
    KillContainerOptions, RemoveContainerOptionsBuilder, StartContainerOptions, WaitContainerOptions,
};
use bollard::{API_DEFAULT_VERSION, Docker, body_full};
use bytes::Bytes;
use futures::StreamExt;
use trogon_sandbox_contract::GuestRuntime;
use trogon_std::docker::{
    TEST_LIFELINE_LABEL, is_missing_container, is_removal_in_progress, list_by_state, list_by_state_until,
};
use trogon_std::env::{ReadEnv, SystemEnv};

use crate::BoundedDocker;
use crate::docker::constants::{CPU_LIMIT_PROBE_IMAGE, DEFAULT_DOCKER_SOCKET, REMOVAL_POLL, REQUEST_TIMEOUT_SECS};
use crate::{
    CheckpointCreateSpec, CheckpointRestoreSpec, ContainerRunSpec, ContainerStartResult, DockerEngine, DockerError,
    InspectStatus, LifelineTie, next_within_idle,
};

/// Whether the daemon failed an image import because a concurrent import of the same name got there first.
fn lost_import_race(error: &bollard::errors::Error) -> bool {
    matches!(error, bollard::errors::Error::DockerResponseServerError { status_code: 500, message }
        if message.contains("AlreadyExists"))
}

/// Docker refuses a container that asks for more cores than the host has, and
/// callers derive `cpu` from a budget rather than a core count.
fn container_cpus(requested: f32, host_cpus: f32) -> f32 {
    requested.min(host_cpus).max(0.1)
}

fn host_cpus() -> f32 {
    std::thread::available_parallelism().map_or(1.0, |n| n.get() as f32)
}

fn non_empty<T>(items: &[T]) -> Option<Vec<T>>
where
    T: Clone,
{
    if items.is_empty() { None } else { Some(items.to_vec()) }
}

fn label_filters(labels: &[(&str, &str)]) -> HashMap<String, Vec<String>> {
    let wanted = labels.iter().map(|(key, value)| format!("{key}={value}")).collect();
    HashMap::from([("label".to_string(), wanted)])
}

fn matching_container_ids(labels: &[(&str, &str)], listed: Vec<bollard::models::ContainerSummary>) -> Vec<String> {
    listed
        .into_iter()
        .filter(|c| {
            c.labels.as_ref().is_some_and(|carried| {
                labels
                    .iter()
                    .all(|(key, value)| carried.get(*key).is_some_and(|v| v == value))
            })
        })
        .filter_map(|c| c.id)
        .collect()
}

/// Collects a streamed response body, failing once `idle` passes without a chunk.
async fn collect_stream(
    stream: impl futures::Stream<Item = Result<Bytes, bollard::errors::Error>>,
    operation: &'static str,
    idle: std::time::Duration,
) -> Result<Vec<u8>, DockerError> {
    let mut stream = std::pin::pin!(stream);
    let mut out = Vec::new();
    while let Some(chunk) = next_within_idle(&mut stream, operation, idle).await? {
        out.extend_from_slice(&chunk.map_err(DockerError::api(operation))?);
    }
    Ok(out)
}

/// The test process lifeline an engine ties its containers to; see [`BollardEngine::with_test_lifeline`].
struct TestLifeline {
    container: String,
    tie: LifelineTie,
}

impl TestLifeline {
    /// Ties a container as `tie` asks, or with the label only when that is all this engine allows.
    fn tie(&self, config: &mut ContainerCreateBody, tie: LifelineTie) {
        config
            .labels
            .get_or_insert_with(Default::default)
            .insert(TEST_LIFELINE_LABEL.to_owned(), self.container.clone());
        if (self.tie, tie) == (LifelineTie::SharedPidNamespace, LifelineTie::SharedPidNamespace) {
            config.host_config.get_or_insert_with(Default::default).pid_mode =
                Some(format!("container:{}", self.container));
        }
    }
}

pub struct BollardEngine {
    client: Docker,
    socket_path: Option<PathBuf>,
    checkpoint_mount_root: PathBuf,
    /// Whether the daemon accepts `NanoCPUs`, probed once on first need.
    cpu_limit: tokio::sync::OnceCell<bool>,
    /// See [`Self::with_test_lifeline`].
    test_lifeline: Option<TestLifeline>,
}

impl BollardEngine {
    /// Connects the way the Docker CLI does (`DOCKER_HOST`, then the default socket).
    pub fn connect() -> Result<Self, DockerError> {
        let host = SystemEnv
            .var("DOCKER_HOST")
            .unwrap_or_else(|_| format!("unix://{DEFAULT_DOCKER_SOCKET}"));
        let socket_path = host.strip_prefix("unix://").map(PathBuf::from);
        let client = Docker::connect_with_host(&host).map_err(DockerError::Connect)?;
        Ok(Self {
            client,
            socket_path,
            checkpoint_mount_root: std::env::temp_dir(),
            cpu_limit: tokio::sync::OnceCell::new(),
            test_lifeline: None,
        })
    }

    /// Connects to the daemon listening on the unix socket at `socket_path`.
    pub fn connect_unix(socket_path: impl Into<PathBuf>) -> Result<Self, DockerError> {
        let socket_path = socket_path.into();
        let path = socket_path.to_str().ok_or_else(|| DockerError::NonUtf8Path {
            what: "docker socket",
            path: socket_path.clone(),
        })?;
        let client =
            Docker::connect_with_unix(path, REQUEST_TIMEOUT_SECS, API_DEFAULT_VERSION).map_err(DockerError::Connect)?;
        Ok(Self {
            client,
            socket_path: Some(socket_path),
            checkpoint_mount_root: std::env::temp_dir(),
            cpu_limit: tokio::sync::OnceCell::new(),
            test_lifeline: None,
        })
    }

    /// The worker can keep restore mounts under its own private state directory.
    pub fn with_checkpoint_mount_root(mut self, root: PathBuf) -> Self {
        self.checkpoint_mount_root = root;
        self
    }

    /// Ties every container this engine creates to the test process lifeline `container`, so a killed test run
    /// leaves none behind. Each is labelled with the lifeline, and the next test process to start one removes the
    /// containers of a lifeline that ended (`trogon_nats::test_support` docs). With
    /// [`LifelineTie::SharedPidNamespace`], a container also joins the lifeline's PID namespace.
    /// Restore targets never join: a restored process needs a PID namespace of its own. Nor may the containers of a
    /// worker with a warm pool: recycling resets a container by killing every process but its PID 1, which in the
    /// lifeline's namespace would end the lifeline. Production never sets this: a shared PID namespace is not
    /// isolation.
    pub fn with_test_lifeline(mut self, container: String, tie: LifelineTie) -> Self {
        self.test_lifeline = Some(TestLifeline { container, tie });
        self
    }

    pub fn client(&self) -> &Docker {
        &self.client
    }

    /// Asks the daemon for a container with a CPU limit from an image that does not exist. Docker checks the limit
    /// before the image and refuses with a `NanoCPUs` error when it cannot set one; any other refusal than "no such
    /// image" is a real failure. Podman looks up the image first, so its 404 only says the daemon did not refuse the
    /// limit up front; on cgroup v2 it passes the limit to the OCI runtime rather than dropping it (#2948). A daemon
    /// that creates the container anyway has accepted the limit, so the probe removes it and reports support.
    async fn probe_cpu_limit(&self) -> Result<bool, DockerError> {
        let body = ContainerCreateBody {
            image: Some(CPU_LIMIT_PROBE_IMAGE.to_string()),
            host_config: Some(HostConfig {
                nano_cpus: Some(1_000_000_000),
                ..Default::default()
            }),
            ..Default::default()
        };
        match self
            .client
            .bounded_create_container(None::<bollard::query_parameters::CreateContainerOptions>, body)
            .await
        {
            Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => Ok(true),
            Err(bollard::errors::Error::DockerResponseServerError { message, .. }) if message.contains("NanoCPUs") => {
                Ok(false)
            }
            Err(error) => Err(DockerError::api("probe CPU limit support")(error)),
            Ok(created) => {
                if let Err(cleanup) = self.remove(&created.id).await {
                    tracing::warn!(container_id = %created.id, %cleanup, "failed to remove CPU limit probe container");
                }
                Ok(true)
            }
        }
    }

    /// Creates a container without starting it. `tie` is how it goes with the test lifeline, if any.
    async fn create_stopped(&self, spec: ContainerRunSpec, tie: LifelineTie) -> Result<String, DockerError> {
        let options = CreateContainerOptionsBuilder::default().name(&spec.name).build();
        let mut config = Self::container_config(&spec, self.enforces_cpu_limit().await?);
        if let Some(lifeline) = &self.test_lifeline {
            lifeline.tie(&mut config, tie);
        }
        let create = self
            .client
            .bounded_create_container(Some(options), config)
            .await
            .map_err(DockerError::api("create_container"))?;
        Ok(create.id)
    }

    /// `cpu_limit` is whether the daemon accepts `NanoCPUs`; without it the container runs unlimited, and the caller
    /// has already refused any request that asked for a CPU size.
    fn container_config(spec: &ContainerRunSpec, cpu_limit: bool) -> ContainerCreateBody {
        let memory_bytes = (spec.memory_mib as i64).saturating_mul(1024 * 1024);
        let nano_cpus = cpu_limit.then(|| (container_cpus(spec.cpu, host_cpus()) * 1_000_000_000.0) as i64);

        let host_config = HostConfig {
            memory: Some(memory_bytes),
            memory_swap: spec.hardening.disable_swap.then_some(memory_bytes),
            pids_limit: spec.hardening.pids_limit,
            readonly_rootfs: spec.hardening.readonly_rootfs.then_some(true),
            security_opt: spec
                .hardening
                .no_new_privileges
                .then(|| vec!["no-new-privileges".to_string()]),
            runtime: spec.hardening.runtime.clone(),
            shm_size: spec
                .hardening
                .shm_size_mib
                .map(|mib| (mib as i64).saturating_mul(1024 * 1024)),
            tmpfs: non_empty(&spec.hardening.tmpfs).map(|mounts| mounts.into_iter().collect()),
            nano_cpus,
            storage_opt: spec
                .disk_mib
                .map(|mib| HashMap::from([("size".to_string(), format!("{mib}m"))])),
            network_mode: Some(spec.network_mode.clone()),
            binds: non_empty(&spec.binds),
            cap_add: non_empty(&spec.cap_add),
            cap_drop: non_empty(&spec.cap_drop),
            port_bindings: non_empty(&spec.exposed_ports).map(|ports| {
                ports
                    .iter()
                    .map(|port| {
                        (
                            format!("{port}/tcp"),
                            Some(vec![PortBinding {
                                host_ip: Some("127.0.0.1".to_string()),
                                host_port: Some("0".to_string()),
                            }]),
                        )
                    })
                    .collect()
            }),
            auto_remove: Some(true),
            ..Default::default()
        };

        ContainerCreateBody {
            image: Some(spec.image.clone()),
            env: non_empty(&spec.env),
            entrypoint: spec.entrypoint_override.clone(),
            cmd: spec.cmd_override.clone(),
            working_dir: spec.working_dir.clone(),
            user: spec.user.clone(),
            exposed_ports: non_empty(&spec.exposed_ports)
                .map(|ports| ports.iter().map(|port| format!("{port}/tcp")).collect()),
            labels: if spec.labels.is_empty() {
                None
            } else {
                Some(spec.labels.clone().into_iter().collect())
            },
            host_config: Some(host_config),
            ..Default::default()
        }
    }

    /// Resolves each of `requested_ports` to its bound `127.0.0.1:{host_port}`
    /// endpoint from `NetworkSettings.ports`, skipping any port Docker did not
    /// bind rather than erroring the whole launch.
    fn resolve_port_endpoints(requested_ports: &[u16], ports: &bollard::models::PortMap) -> HashMap<u16, String> {
        let mut endpoints = HashMap::new();
        for port in requested_ports {
            let key = format!("{port}/tcp");
            let Some(Some(bindings)) = ports.get(&key) else {
                continue;
            };
            let Some(host_port) = bindings.first().and_then(|b| b.host_port.as_ref()) else {
                continue;
            };
            endpoints.insert(*port, format!("127.0.0.1:{host_port}"));
        }
        endpoints
    }

    /// Blocks until the container exits and returns its exit status code.
    pub async fn wait_container_exit(&self, container_id: &str) -> Result<i64, DockerError> {
        let mut wait = self.client.wait_container(container_id, None::<WaitContainerOptions>);
        let result = wait
            .next()
            .await
            .ok_or(DockerError::WaitReturnedNothing)?
            .map_err(DockerError::api("wait_container"))?;
        Ok(result.status_code)
    }

    /// The guest this daemon's containers run as on its own CPU, or `None` when that is not Linux on an architecture
    /// leases can name. Containers share the daemon host's kernel, so this asks the daemon: the worker may be built for
    /// another architecture or reach a daemon on another machine. An image the daemon could run through a QEMU binfmt
    /// handler is emulated, and the daemon does not report those handlers.
    pub async fn guest(&self) -> Result<Option<GuestRuntime>, DockerError> {
        let info = self.client.bounded_info().await.map_err(DockerError::api("info"))?;
        Ok(info
            .architecture
            .filter(|_| info.os_type.as_deref() == Some("linux"))
            .and_then(|architecture| architecture.parse().ok())
            .map(GuestRuntime::native_linux))
    }

    /// Whether the daemon reports experimental mode enabled (needed for checkpoints).
    pub async fn experimental_enabled(&self) -> Result<bool, DockerError> {
        let info = self.client.bounded_info().await.map_err(DockerError::api("info"))?;
        Ok(info.experimental_build.unwrap_or(false))
    }
}

mod checkpoint;

#[async_trait]
impl DockerEngine for BollardEngine {
    async fn enforces_cpu_limit(&self) -> Result<bool, DockerError> {
        self.cpu_limit.get_or_try_init(|| self.probe_cpu_limit()).await.copied()
    }

    async fn create_and_start(&self, spec: ContainerRunSpec) -> Result<ContainerStartResult, DockerError> {
        let exposed_ports = spec.exposed_ports.clone();
        let container_id = self.create_container_stopped(spec).await?;
        if let Err(source) = self
            .client
            .bounded_start_container(&container_id, None::<StartContainerOptions>)
            .await
        {
            if let Err(cleanup) = self.remove(&container_id).await {
                tracing::warn!(%container_id, %cleanup, "failed to remove container after start failure");
            }
            return Err(DockerError::api("start_container")(source));
        }

        let port_endpoints = if exposed_ports.is_empty() {
            HashMap::new()
        } else {
            let detail = self
                .client
                .bounded_inspect_container(&container_id, None::<InspectContainerOptions>)
                .await
                .map_err(DockerError::api("inspect_container"))?;
            detail
                .network_settings
                .and_then(|settings| settings.ports)
                .map(|ports| Self::resolve_port_endpoints(&exposed_ports, &ports))
                .unwrap_or_default()
        };

        Ok(ContainerStartResult {
            container_id,
            port_endpoints,
        })
    }

    async fn ensure_image(&self, image: &str) -> Result<(), DockerError> {
        if self.image_identity(image).await?.is_some() {
            return Ok(());
        }
        if crate::image_ref::is_content_identity(image) {
            // A local content identity names no repository, so asking a registry to
            // pull it could only ever fetch a name that does not exist. Fail instead:
            // the caller that pinned the image by identity must provide it locally.
            return Err(DockerError::LocalImageAbsent {
                image: image.to_owned(),
            });
        }
        // The Engine API, unlike `docker run`, never pulls on its own. The daemon pulls through
        // its own registry mirror and credentials.
        let options = CreateImageOptionsBuilder::default().from_image(image).build();
        let mut stream = std::pin::pin!(self.client.create_image(Some(options), None, None));
        let idle = self.client.timeout();
        while let Some(progress) = next_within_idle(&mut stream, "create_image pull", idle).await? {
            progress.map_err(DockerError::api("create_image pull"))?;
        }
        Ok(())
    }

    async fn image_identity(&self, image: &str) -> Result<Option<String>, DockerError> {
        match self.client.bounded_inspect_image(image).await {
            Ok(inspect) => inspect.id.map(Some).ok_or_else(|| DockerError::ImageIdentityMissing {
                image: image.to_owned(),
            }),
            Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => Ok(None),
            Err(error) => Err(DockerError::api("inspect_image")(error)),
        }
    }

    async fn create_container_stopped(&self, spec: ContainerRunSpec) -> Result<String, DockerError> {
        self.create_stopped(spec, LifelineTie::SharedPidNamespace).await
    }

    async fn create_checkpoint_target(&self, spec: ContainerRunSpec) -> Result<String, DockerError> {
        self.create_restore_target(spec).await
    }

    async fn inspect(&self, container_id: &str) -> Result<InspectStatus, DockerError> {
        let detail = self
            .client
            .bounded_inspect_container(container_id, None::<InspectContainerOptions>)
            .await
            .map_err(DockerError::api("inspect_container"))?;

        let state = detail.state.ok_or(DockerError::ContainerStateMissing)?;

        Ok(match state.status {
            Some(ContainerStateStatusEnum::RUNNING) => InspectStatus::Running,
            Some(ContainerStateStatusEnum::CREATED)
            | Some(ContainerStateStatusEnum::RESTARTING)
            | Some(ContainerStateStatusEnum::PAUSED) => InspectStatus::Pending,
            Some(ContainerStateStatusEnum::EXITED) => InspectStatus::Exited(state.exit_code.unwrap_or(-1) as i32),
            Some(ContainerStateStatusEnum::REMOVING) | Some(ContainerStateStatusEnum::DEAD) => {
                InspectStatus::Failed("container is dead".into())
            }
            other => InspectStatus::Failed(format!("unknown docker status: {other:?}")),
        })
    }

    async fn kill(&self, container_id: &str) -> Result<(), DockerError> {
        match self
            .client
            .bounded_kill_container(container_id, None::<KillContainerOptions>)
            .await
        {
            Ok(()) => Ok(()),
            // 409: the container exists but is not running, so there is nothing left to kill.
            Err(bollard::errors::Error::DockerResponseServerError { status_code: 409, .. }) => Ok(()),
            Err(error) if is_missing_container(&error, container_id) => Ok(()),
            Err(error) => Err(DockerError::api("kill_container")(error)),
        }
    }

    async fn list_by_labels(&self, labels: &[(&str, &str)]) -> Result<Vec<String>, DockerError> {
        let filters = label_filters(labels);
        // One state at a time, so a container stuck in `removing` cannot fail the listing; see [`list_by_state`].
        let listed = list_by_state(&filters, |options| self.client.bounded_list_containers(options))
            .await
            .map_err(DockerError::api("list_containers"))?;
        Ok(matching_container_ids(labels, listed))
    }

    async fn list_by_labels_until(
        &self,
        labels: &[(&str, &str)],
        deadline: tokio::time::Instant,
    ) -> Result<Vec<String>, DockerError> {
        let filters = label_filters(labels);
        let listed = list_by_state_until(deadline, &filters, |options| {
            self.client.bounded_list_containers(options)
        })
        .await
        .map_err(DockerError::api("list_containers"))?;
        Ok(matching_container_ids(labels, listed))
    }

    async fn remove(&self, container_id: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptionsBuilder::default().force(true).build();
        let deadline = tokio::time::Instant::now() + self.client.timeout();
        loop {
            match self
                .client
                .bounded_remove_container(container_id, Some(options.clone()))
                .await
            {
                Ok(()) => return Ok(()),
                Err(error) if is_missing_container(&error, container_id) => return Ok(()),
                // The container is still there, and callers take `Ok` to mean it is gone.
                Err(error) if is_removal_in_progress(&error) && tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(REMOVAL_POLL).await;
                }
                Err(error) => return Err(DockerError::api("remove_container")(error)),
            }
        }
    }

    async fn commit(&self, container_id: &str, repo: &str, tag: &str) -> Result<String, DockerError> {
        let options = CommitContainerOptionsBuilder::default()
            .container(container_id)
            .repo(repo)
            .tag(tag)
            .build();
        let response = self
            .client
            .bounded_commit_container(options, ContainerConfig::default())
            .await
            .map_err(DockerError::api("commit_container"))?;
        Ok(response.id)
    }

    async fn export_rootfs(&self, container_id: &str) -> Result<Vec<u8>, DockerError> {
        collect_stream(
            self.client.export_container(container_id),
            "export_container stream",
            self.client.timeout(),
        )
        .await
    }

    async fn import_rootfs(&self, tar: &[u8], repo: &str, tag: &str) -> Result<String, DockerError> {
        let options = CreateImageOptionsBuilder::default()
            .from_src("-")
            .repo(repo)
            .tag(tag)
            .build();
        let mut import_stream = std::pin::pin!(self.client.create_image(
            Some(options),
            Some(body_full(Bytes::copy_from_slice(tar))),
            None
        ));
        let idle = self.client.timeout();

        let reference = format!("{repo}:{tag}");
        let mut image_id = reference.clone();
        while let Some(info) = next_within_idle(&mut import_stream, "create_image import stream", idle).await? {
            match info {
                Ok(info) => {
                    if let Some(id) = info.id {
                        image_id = id;
                    }
                }
                // Two imports of the same name race inside the daemon: one deletes the existing
                // image, the other recreates it first, and the first then fails with AlreadyExists.
                // The tag is content-addressed, so whichever import won holds the same image.
                Err(error)
                    if lost_import_race(&error) && self.client.bounded_inspect_image(&reference).await.is_ok() =>
                {
                    return Ok(reference);
                }
                Err(error) => return Err(DockerError::api("create_image import stream")(error)),
            }
        }
        Ok(image_id)
    }

    async fn create_checkpoint_leave_running(
        &self,
        container_id: &str,
        spec: &CheckpointCreateSpec,
    ) -> Result<(), DockerError> {
        if self.socket_path.is_none() {
            return Err(DockerError::CheckpointDaemonNotLocal);
        }
        std::fs::create_dir_all(&spec.checkpoint_dir).map_err(|source| DockerError::CheckpointDir {
            dir: spec.checkpoint_dir.clone(),
            source,
        })?;

        let options = CreateCheckpointOptions {
            checkpoint_id: spec.checkpoint_id.clone(),
            checkpoint_dir: Some(spec.checkpoint_dir.clone()),
            exit: false,
        };

        self.client
            .bounded_create_checkpoint(container_id, options)
            .await
            .map_err(DockerError::api(
                "create_checkpoint (requires experimental daemon + CRIU)",
            ))?;

        let listed = self
            .client
            .bounded_list_checkpoints(
                container_id,
                Some(ListCheckpointsOptions {
                    checkpoint_dir: Some(spec.checkpoint_dir.clone()),
                }),
            )
            .await
            .map_err(DockerError::api("list_checkpoints after create"))?;

        if !listed.iter().any(|c| c.name == spec.checkpoint_id) {
            return Err(DockerError::CheckpointNotVisible {
                checkpoint_id: spec.checkpoint_id.clone(),
            });
        }

        Ok(())
    }

    async fn start_from_checkpoint(&self, container_id: &str, spec: &CheckpointRestoreSpec) -> Result<(), DockerError> {
        // bollard's StartContainerOptions lacks the checkpoint query parameters, so the
        // Engine API call goes out directly on the daemon's unix socket.
        self.start_container_with_checkpoint(container_id, spec).await
    }
}

#[cfg(test)]
mod tests;
