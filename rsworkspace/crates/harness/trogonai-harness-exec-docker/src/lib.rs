//! Opt-in command containers sharing the Docker daemon's kernel, not VM isolation.
//!
//! Only the workspace is mounted. Networking, host environment inheritance,
//! privileged mode, and socket mounts are unavailable. Images must already exist.

#![forbid(unsafe_code)]

mod constants;
mod control;
mod relay;
mod relay_protocol;
mod transport;
pub use constants::{MAX_OUTPUT_BYTES, MAX_RUN_TIME, OWNER_LABEL};
pub use relay::EgressBroker;

use std::io::Read;
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use constants::ATTEMPT_LABEL;
use futures_util::StreamExt;
use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_harness_host::{
    AgentIdentity, ExecutionBackend, ExecutionError, ExecutionOutcome, ExecutionRequest, Pipeline, PipelineEvent,
    PipelineEvents, PipelineSpawn, PipelineStream, ProcessError, ProcessOutput,
};

/// A validated resource owner, separate from names a model can influence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerId(String);

impl OwnerId {
    /// Accepts an unpredictable 128-bit owner encoded as lowercase hexadecimal.
    pub fn new(value: impl Into<String>) -> Result<Self, DockerError> {
        let value = value.into();
        if value.len() != 32 || !value.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
            return Err(DockerError::Configuration(
                "owner must be 32 lowercase hexadecimal characters".into(),
            ));
        }
        Ok(Self(value))
    }

    /// Value recorded on every container this owner creates.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A Docker configuration or lifecycle failure.
#[derive(Debug, thiserror::Error)]
pub enum DockerError {
    /// An input would widen or make the isolation boundary ambiguous.
    #[error("invalid Docker execution configuration: {0}")]
    Configuration(String),
    /// A daemon operation failed or could not be confirmed.
    #[error("Docker operation failed: {0}")]
    Operation(String),
}

/// How the daemon maps a container's user IDs onto the host.
///
/// The workspace is a bind mount, so whoever the container runs as must be
/// the host user that owns it, or commands cannot write their own workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DaemonUsers {
    /// Container IDs are host IDs, so the caller's own IDs own the workspace.
    Shared,
    /// The daemon runs inside the caller's user namespace. Container root is
    /// the caller; any other ID is an unprivileged subordinate one that does
    /// not own the workspace.
    Rootless,
}

/// One explicitly selected workspace and immutable image.
#[derive(Clone)]
pub struct DockerBackend {
    workspace: PathBuf,
    image: String,
    owner: OwnerId,
    docker: Option<PathBuf>,
    egress: Option<Arc<dyn EgressBroker>>,
    /// Asked of the daemon on the first command, not at construction, which
    /// promises not to contact the daemon.
    daemon_users: Arc<OnceLock<DaemonUsers>>,
}

impl DockerBackend {
    /// Configures a workspace without launching or pulling anything.
    ///
    /// The image must be pinned by digest or a local SHA256 image ID. Workspace
    /// contents are writable and remain on the host after commands finish.
    pub fn new(workspace: impl AsRef<Path>, image: impl Into<String>, owner: OwnerId) -> Result<Self, DockerError> {
        let workspace = workspace
            .as_ref()
            .canonicalize()
            .map_err(|e| DockerError::Configuration(e.to_string()))?;
        let image = image.into();
        let digest = image
            .strip_prefix("sha256:")
            .or_else(|| image.rsplit_once("@sha256:").map(|(_, digest)| digest));
        if !digest.is_some_and(|digest| digest.len() == 64 && digest.bytes().all(|c| c.is_ascii_hexdigit()))
            || image.starts_with('-')
            || image.bytes().any(|c| c.is_ascii_whitespace())
        {
            return Err(DockerError::Configuration(
                "image must be pinned with @sha256: or a sha256: image ID".into(),
            ));
        }
        if !workspace.is_dir()
            || workspace.parent().is_none()
            || workspace.to_str().is_none_or(|p| p.contains([',', '\n', '\r']))
        {
            return Err(DockerError::Configuration(
                "workspace must be a non-root directory representable as a Docker mount".into(),
            ));
        }
        if workspace_is_home_directory(&trogonai_harness_host_native::ProcessEnvironment, &workspace) {
            return Err(DockerError::Configuration(
                "the home directory cannot be an execution workspace".into(),
            ));
        }
        reject_sockets(&workspace)?;
        let docker = resolve_docker(&workspace)?;
        Ok(Self {
            workspace,
            image,
            owner,
            docker,
            egress: None,
            daemon_users: Arc::new(OnceLock::new()),
        })
    }

    /// Routes networking through a host-owned proxy without enabling a network interface.
    ///
    /// The image must contain `/usr/local/bin/trogonai-egress-relay`. A missing
    /// relay or failed readiness handshake refuses execution instead of
    /// enabling direct networking.
    #[must_use]
    pub fn with_egress(mut self, broker: Arc<dyn EgressBroker>) -> Self {
        self.egress = Some(broker);
        self
    }

    /// The label identity needed to recover containers after an abrupt owner exit.
    pub fn owner(&self) -> &OwnerId {
        &self.owner
    }

    /// Deletes only containers carrying this exact owner label.
    ///
    /// Call this only after the owner has stopped executing commands. A live
    /// owner must not have its active containers collected as orphans.
    pub fn cleanup_orphans(&self) -> Result<(), DockerError> {
        let docker = self.executable().map_err(|e| DockerError::Operation(e.to_string()))?;
        let reply = control::control(
            docker,
            &[
                "ps".into(),
                "--all".into(),
                "--quiet".into(),
                "--filter".into(),
                format!("label={OWNER_LABEL}={}", self.owner.as_str()),
            ],
        )
        .map_err(|e| DockerError::Operation(e.to_string()))?;
        if !reply.status.success() {
            return Err(DockerError::Operation(
                String::from_utf8_lossy(&reply.stderr).into_owned(),
            ));
        }
        for id in String::from_utf8_lossy(&reply.stdout).lines() {
            if id.len() < 12 || id.len() > 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(DockerError::Operation("daemon returned an invalid container ID".into()));
            }
            control::remove(docker, id).map_err(|e| DockerError::Operation(e.to_string()))?;
        }
        Ok(())
    }

    fn executable(&self) -> Result<&Path, ProcessError> {
        self.docker
            .as_deref()
            .ok_or_else(|| ProcessError::NotFound("docker".into()))
    }

    /// How this daemon maps users, asked once and kept for the backend's life.
    fn daemon_users(&self, docker: &Path) -> Result<DaemonUsers, ProcessError> {
        if let Some(users) = self.daemon_users.get() {
            return Ok(*users);
        }
        let reply = control::control(
            docker,
            &["info".into(), "--format".into(), "{{json .SecurityOptions}}".into()],
        )?;
        if !reply.status.success() {
            return Err(ProcessError::SpawnFailed(format!(
                "Docker info refused before command delivery: {}",
                String::from_utf8_lossy(&reply.stderr)
            )));
        }
        let users = daemon_users_from_security_options(&reply.stdout)?;
        // A concurrent first command may have stored the same answer already.
        let _ = self.daemon_users.set(users);
        Ok(users)
    }

    fn create_arguments(
        &self,
        command: &trogonai_harness_host::Command,
        name: &str,
        users: impl FnOnce() -> Result<DaemonUsers, ProcessError>,
    ) -> Result<Vec<String>, DockerError> {
        reject_sockets(&self.workspace)?;
        let agent = AgentIdentity::TROGONAI;
        if command
            .env
            .iter()
            .any(|(name, value)| name != agent.variable() || value != agent.name())
        {
            return Err(DockerError::Configuration(
                "environment forwarding is unsupported; secrets must never enter Docker argv".into(),
            ));
        }
        let cwd = command
            .cwd
            .as_deref()
            .unwrap_or(&self.workspace)
            .canonicalize()
            .map_err(|e| DockerError::Configuration(e.to_string()))?;
        let relative = cwd
            .strip_prefix(&self.workspace)
            .map_err(|_| DockerError::Configuration("command directory is outside the workspace".into()))?;
        let guest_cwd = Path::new("/workspace").join(relative);
        let guest_cwd = guest_cwd
            .to_str()
            .ok_or_else(|| DockerError::Configuration("command directory is not UTF-8".into()))?;
        let mut arguments: Vec<String> = [
            "create",
            "--pull=never",
            "--name",
            name,
            "--label",
            &format!("{OWNER_LABEL}={}", self.owner.as_str()),
            "--label",
            &format!("{ATTEMPT_LABEL}={name}"),
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=128",
            "--memory=512m",
            "--memory-swap=512m",
            "--cpus=1",
            "--ulimit=nofile=256:256",
            "--log-driver=none",
            "--tmpfs=/tmp:rw,nosuid,nodev,noexec,size=64m",
            "--mount",
            &format!(
                "type=bind,source={},target=/workspace,bind-propagation=rprivate",
                self.workspace.display()
            ),
            "--workdir",
            guest_cwd,
            "--interactive",
            "--entrypoint",
            if self.egress.is_some() {
                relay::GUEST_PROGRAM
            } else {
                &command.program
            },
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        // Asked last, so a request refused above never waits on the daemon.
        let users = users().map_err(|e| DockerError::Operation(e.to_string()))?;
        arguments.extend(["--user".into(), container_user(users)]);
        if !command.env.is_empty() {
            arguments.extend(["--env".into(), format!("{}={}", agent.variable(), agent.name())]);
        }
        arguments.push(self.image.clone());
        if self.egress.is_some() {
            arguments.extend(["--wait-exec".into(), command.program.clone()]);
        }
        arguments.extend(command.args.iter().cloned());
        Ok(arguments)
    }

    fn start_request(&self, mut pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        if pipeline.stages.len() != 1 {
            return Err(ProcessError::SpawnFailed(
                "Docker accepts one command; put pipelines inside the container shell".into(),
            ));
        }
        if pipeline.cancel.is_cancelled() || pipeline.force.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        if pipeline
            .input
            .as_ref()
            .is_some_and(|input| input.len() > MAX_OUTPUT_BYTES)
        {
            return Err(ProcessError::SpawnFailed(
                "Docker command input exceeds the byte limit".into(),
            ));
        }
        let name = AttemptId::new()?.container_name(&self.owner);
        let docker = self.executable()?;
        let args = self
            .create_arguments(&pipeline.stages[0], &name, || self.daemon_users(docker))
            .map_err(|e| ProcessError::SpawnFailed(e.to_string()))?;
        let mut container = transport::Container::pending(docker.to_path_buf(), name, self.owner.clone());
        let created = control::control(docker, &args)?;
        if !created.status.success() {
            return Err(ProcessError::SpawnFailed(format!(
                "Docker create refused before command delivery: {}",
                String::from_utf8_lossy(&created.stderr)
            )));
        }
        container.confirm_created();
        pipeline.deadline = Some(pipeline.deadline.unwrap_or(MAX_RUN_TIME).min(MAX_RUN_TIME));
        transport::start(container, pipeline, self.egress.clone())
    }
}

struct AttemptId([u8; 16]);

impl AttemptId {
    fn new() -> Result<Self, ProcessError> {
        let mut bytes = [0; 16];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut source| source.read_exact(&mut bytes))
            .map_err(|error| {
                ProcessError::SpawnFailed(format!("cannot allocate a secure execution identity: {error}"))
            })?;
        Ok(Self(bytes))
    }

    fn container_name(&self, owner: &OwnerId) -> String {
        let random: String = self.0.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("trogonai-{}-{random}", owner.as_str())
    }
}

/// Reads the daemon's `SecurityOptions`, a JSON list such as
/// `["name=seccomp,profile=builtin","name=rootless"]`.
///
/// An answer that is not that list is refused rather than read as a shared
/// daemon, because guessing wrong leaves every command unable to write its
/// workspace.
fn daemon_users_from_security_options(stdout: &[u8]) -> Result<DaemonUsers, ProcessError> {
    let options: Vec<String> = serde_json::from_slice(stdout).map_err(|error| {
        ProcessError::SpawnFailed(format!("Docker info did not report its security options: {error}"))
    })?;
    let rootless = options
        .iter()
        .any(|option| option.split(',').any(|field| field == "name=rootless"));
    Ok(if rootless {
        DaemonUsers::Rootless
    } else {
        DaemonUsers::Shared
    })
}

/// The `--user` a container runs as so the host user owns what it writes.
///
/// Under a rootless daemon container root is already the unprivileged
/// caller; the host IDs would instead map to a subordinate ID that does not
/// own the workspace. Capabilities stay dropped and privilege escalation stays
/// disabled either way.
fn container_user(users: DaemonUsers) -> String {
    match users {
        DaemonUsers::Rootless => "0:0".into(),
        #[cfg(unix)]
        DaemonUsers::Shared => format!(
            "{}:{}",
            rustix::process::getuid().as_raw(),
            rustix::process::getgid().as_raw()
        ),
        #[cfg(not(unix))]
        DaemonUsers::Shared => "65534:65534".into(),
    }
}

/// Whether `environment` names `workspace` as its home directory.
///
/// Reads `HOME` through the same accessor every other host reader uses, so a
/// relative or empty `HOME` counts as unset and cannot match a workspace.
fn workspace_is_home_directory(environment: &dyn trogonai_harness_host::Environment, workspace: &Path) -> bool {
    trogonai_harness_host::profile_home(environment)
        .map(trogonai_harness_host::HomeDirectory::into_path_buf)
        .and_then(|home| home.canonicalize().ok())
        .as_deref()
        == Some(workspace)
}

fn resolve_docker(workspace: &Path) -> Result<Option<PathBuf>, DockerError> {
    let Some(search_path) = SystemEnv.var_os("PATH") else {
        return Ok(None);
    };
    for directory in std::env::split_paths(&search_path) {
        let candidate = directory.join(if cfg!(windows) { "docker.exe" } else { "docker" });
        let Ok(metadata) = candidate.metadata() else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        #[cfg(unix)]
        {
            if metadata.permissions().mode() & 0o111 == 0 {
                continue;
            }
        }
        let executable = candidate
            .canonicalize()
            .map_err(|e| DockerError::Configuration(e.to_string()))?;
        if executable.starts_with(workspace) {
            return Err(DockerError::Configuration(
                "the Docker executable cannot be inside the mounted workspace".into(),
            ));
        }
        return Ok(Some(executable));
    }
    Ok(None)
}

#[async_trait]
impl PipelineSpawn for DockerBackend {
    async fn start(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        self.start_request(pipeline)
    }
}

#[async_trait]
impl ExecutionBackend for DockerBackend {
    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionOutcome<ProcessOutput>, ExecutionError> {
        let mut pipeline = Pipeline::of(vec![request.command.clone()]).stopped_by(request.cancel);
        pipeline.deadline = request.command.timeout;
        pipeline.input = request.command.stdin;
        let mut events = match self.start_request(pipeline) {
            Ok(events) => events,
            Err(ProcessError::NotFound(_)) => return Ok(ExecutionOutcome::NotThere),
            Err(error) => return Err(execution_error(error)),
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let limit = request.output_limit.min(MAX_OUTPUT_BYTES);
        while let Some(event) = events.next().await {
            match event.map_err(execution_error)? {
                PipelineEvent::Wrote { stream, bytes, .. } => {
                    if stdout.len().saturating_add(stderr.len()).saturating_add(bytes.len()) > limit {
                        return Err(ExecutionError::OutputLimit);
                    }
                    match stream {
                        PipelineStream::Stdout => stdout.extend(bytes),
                        PipelineStream::Stderr => stderr.extend(bytes),
                    }
                }
                PipelineEvent::Ended { status, .. } => {
                    return Ok(ExecutionOutcome::Ran(ProcessOutput {
                        completeness: trogonai_harness_host::OutputCompleteness::Complete,
                        status,
                        stdout,
                        stderr,
                    }));
                }
            }
        }
        Err(ExecutionError::DeliveryUnknown(
            "Docker stream closed without a result".into(),
        ))
    }
}

#[async_trait]
impl trogonai_harness_host::ProcessSpawn for DockerBackend {
    async fn run(&self, command: trogonai_harness_host::Command) -> Result<ProcessOutput, ProcessError> {
        match self
            .execute(ExecutionRequest {
                command,
                cancel: trogonai_harness_host::CancelToken::new(),
                output_limit: MAX_OUTPUT_BYTES,
            })
            .await
        {
            Ok(ExecutionOutcome::Ran(output)) => Ok(output),
            Ok(ExecutionOutcome::NotThere | ExecutionOutcome::RequestNotDelivered) => Err(ProcessError::SpawnFailed(
                "selected Docker executor did not run the command; local fallback is forbidden".into(),
            )),
            Err(ExecutionError::Cancelled) => Err(ProcessError::Cancelled),
            Err(ExecutionError::TimedOut) => Err(ProcessError::Timeout(MAX_RUN_TIME)),
            Err(error) => Err(ProcessError::SpawnFailed(error.to_string())),
        }
    }
}

fn execution_error(error: ProcessError) -> ExecutionError {
    match error {
        ProcessError::Cancelled => ExecutionError::Cancelled,
        ProcessError::Timeout(_) => ExecutionError::TimedOut,
        ProcessError::NotFound(name) => ExecutionError::Refused(name),
        ProcessError::SpawnFailed(message) => ExecutionError::DeliveryUnknown(message),
    }
}

fn reject_sockets(root: &Path) -> Result<(), DockerError> {
    let mut pending = vec![root.to_path_buf()];
    let mut inspected = 0_usize;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(directory).map_err(|e| DockerError::Configuration(e.to_string()))? {
            let entry = entry.map_err(|e| DockerError::Configuration(e.to_string()))?;
            inspected += 1;
            if inspected > 1_000_000 {
                return Err(DockerError::Configuration(
                    "workspace exceeds socket audit entry limit".into(),
                ));
            }
            let kind = entry
                .file_type()
                .map_err(|e| DockerError::Configuration(e.to_string()))?;
            #[cfg(unix)]
            {
                if kind.is_socket() {
                    return Err(DockerError::Configuration(
                        "workspace contains a socket; socket mounts are forbidden".into(),
                    ));
                }
            }
            if kind.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
