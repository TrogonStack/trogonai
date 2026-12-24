use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use bollard::query_parameters::{CreateContainerOptionsBuilder, WaitContainerOptions};
use bytes::Bytes;
use futures::StreamExt;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use hyperlocal::UnixConnector;

use super::BollardEngine;
use crate::BoundedDocker;
use crate::docker::constants::REQUEST_TIMEOUT_SECS;
use crate::{CheckpointRestoreSpec, ContainerRunSpec, DockerEngine, DockerError, LifelineTie};

impl BollardEngine {
    /// Docker accepts a custom capture directory, but starts only by name from the
    /// target container's own checkpoints directory.
    pub(super) async fn start_container_with_checkpoint(
        &self,
        container_id: &str,
        spec: &CheckpointRestoreSpec,
    ) -> Result<(), DockerError> {
        let socket = self.socket_path.as_ref().ok_or(DockerError::CheckpointDaemonNotLocal)?;
        if container_id.len() != 64
            || !container_id.bytes().all(|c| c.is_ascii_hexdigit())
            || !valid_checkpoint_name(&spec.checkpoint_id)
        {
            return Err(DockerError::CheckpointIdentifier);
        }
        let client = self
            .client
            .bounded_negotiate_version()
            .await
            .map_err(DockerError::api("negotiate_version"))?;
        let root = client
            .bounded_info()
            .await
            .map_err(DockerError::api("info"))?
            .docker_root_dir
            .map(PathBuf::from)
            .filter(|root| root.is_absolute())
            .ok_or(DockerError::CheckpointDataRoot)?;
        let parent = root.join("containers").join(container_id).join("checkpoints");
        let source = Path::new(&spec.checkpoint_dir).join(&spec.checkpoint_id);
        let staged = tokio::task::spawn_blocking(move || stage_checkpoint(&source, &parent))
            .await
            .map_err(DockerError::CheckpointStageTask)?
            .map_err(DockerError::CheckpointStage)?;
        let name = staged
            .path()
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(DockerError::CheckpointIdentifier)?;
        let query = serde_urlencoded::to_string([("checkpoint", name)]).map_err(DockerError::CheckpointQuery)?;
        let path = format!("/v{}/containers/{container_id}/start?{query}", client.client_version());

        let client: Client<UnixConnector, Full<Bytes>> = Client::builder(TokioExecutor::new()).build(UnixConnector);
        let request = Request::builder()
            .method(Method::POST)
            .uri(hyperlocal::Uri::new(socket, &path))
            .body(Full::new(Bytes::new()))
            .map_err(DockerError::CheckpointRequestBuild)?;

        // Each start uploads common blobs to containerd. Its content store can
        // reject simultaneous commits even for different checkpoint names.
        let lock = tokio::task::spawn_blocking(move || {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(root.join("trogon-checkpoint-start.lock"))?;
            file.lock()?;
            std::io::Result::Ok(file)
        })
        .await
        .map_err(DockerError::CheckpointStageTask)?
        .map_err(DockerError::CheckpointStartLock)?;
        let response = tokio::time::timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS), client.request(request))
            .await
            .map_err(DockerError::CheckpointTimeout)?
            .map_err(DockerError::CheckpointRequest)?;
        drop(lock);
        let status = response.status();
        if !status.is_success() {
            let body = response
                .into_body()
                .collect()
                .await
                .map(|b| String::from_utf8_lossy(&b.to_bytes()).into_owned())
                .unwrap_or_default();
            return Err(DockerError::CheckpointRejected { status, body });
        }
        self.enable_checkpoint_loopback(container_id).await
    }

    async fn enable_checkpoint_loopback(&self, id: &str) -> Result<(), DockerError> {
        let inspect = self
            .client
            .bounded_inspect_container(id, None)
            .await
            .map_err(DockerError::api("inspect restored container"))?;
        if inspect.config.and_then(|c| c.network_disabled) != Some(true) {
            return Ok(());
        }
        let invalid = |message| DockerError::CheckpointLoopback(std::io::Error::other(message));
        let pid = inspect
            .state
            .and_then(|s| s.pid)
            .filter(|p| *p > 0)
            .ok_or_else(|| invalid("restored task has no PID"))?;
        let task = std::fs::File::open(format!("/proc/{pid}")).map_err(DockerError::CheckpointLoopback)?;
        let proc = PathBuf::from(format!("/proc/self/fd/{}", task.as_raw_fd()));
        let ns = std::fs::File::open(proc.join("ns/net")).map_err(DockerError::CheckpointLoopback)?;
        let target = ns.metadata().map_err(DockerError::CheckpointLoopback)?;
        for path in ["/proc/self/ns/net", "/proc/1/ns/net"] {
            let host = std::fs::metadata(path).map_err(DockerError::CheckpointLoopback)?;
            if host.dev() == target.dev() && host.ino() == target.ino() {
                return Err(invalid("restore target shares a host network namespace"));
            }
        }
        // PID numbers returned by a socket-mounted daemon may name unrelated tasks
        // in the worker's PID namespace. Prove membership from the host's cgroup
        // record before using the pinned namespace descriptor.
        let cgroups = std::fs::read_to_string(proc.join("cgroup")).map_err(DockerError::CheckpointLoopback)?;
        let scope = format!("docker-{id}.scope");
        if !cgroups.lines().any(|line| {
            line.splitn(3, ':')
                .nth(2)
                .is_some_and(|path| path.split('/').any(|part| part == id || part == scope))
        }) {
            return Err(invalid(
                "cannot verify Docker task cgroup from the worker PID namespace",
            ));
        }
        let current = self
            .client
            .bounded_inspect_container(id, None)
            .await
            .map_err(DockerError::api("recheck restored task PID"))?;
        if current.state.and_then(|s| s.pid) != Some(pid) {
            return Err(invalid("restored task changed during namespace lookup"));
        }
        // The open namespace fd pins the target through exec. Run the host's ip
        // utility with only its network namespace changed.
        let path = format!("/proc/{}/fd/{}", std::process::id(), ns.as_raw_fd());
        let result = tokio::process::Command::new("nsenter")
            .arg(format!("--net={path}"))
            .args(["--", "ip", "link", "set", "dev", "lo", "up"])
            .output()
            .await
            .map_err(DockerError::CheckpointLoopback)?;
        if !result.status.success() {
            return Err(DockerError::CheckpointLoopback(std::io::Error::other(
                String::from_utf8_lossy(&result.stderr).into_owned(),
            )));
        }
        Ok(())
    }

    pub(super) async fn create_restore_target(&self, mut spec: ContainerRunSpec) -> Result<String, DockerError> {
        if self.socket_path.is_none() {
            return Err(DockerError::CheckpointDaemonNotLocal);
        }
        // A restored process needs a PID namespace of its own, so a restore target never joins the test lifeline's.
        if spec.network_mode != "none" {
            return self.create_stopped(spec, LifelineTie::LabelOnly).await;
        }
        let dir = offline_network_files(&self.checkpoint_mount_root).map_err(DockerError::CheckpointNetworkFiles)?;
        let base = dir.path().to_str().ok_or_else(|| DockerError::NonUtf8Path {
            what: "offline network files",
            path: dir.path().to_owned(),
        })?;
        for name in ["hosts", "hostname", "resolv.conf"] {
            spec.binds.push(format!("{base}/{name}:/etc/{name}:ro"));
        }
        let options = CreateContainerOptionsBuilder::default().name(&spec.name).build();
        let mut config = Self::container_config(&spec, self.enforces_cpu_limit().await?);
        // The restored task has PID zero before Start. Skip libnetwork's pre-start
        // namespace attachment, preserving the runtime's private network namespace.
        config.network_disabled = Some(true);
        if let Some(lifeline) = &self.test_lifeline {
            lifeline.tie(&mut config, LifelineTie::LabelOnly);
        }
        let id = self
            .client
            .bounded_create_container(Some(options), config)
            .await
            .map_err(DockerError::api("create checkpoint target"))?
            .id;
        let client = self.client.clone();
        let target = id.clone();
        tokio::spawn(async move {
            let options = WaitContainerOptions {
                condition: "removed".into(),
            };
            loop {
                let result = client.wait_container(&target, Some(options.clone())).next().await;
                match result {
                    Some(Ok(_))
                    | Some(Err(
                        bollard::errors::Error::DockerContainerWaitError { .. }
                        | bollard::errors::Error::DockerResponseServerError { status_code: 404, .. },
                    )) => break,
                    _ => tokio::time::sleep(Duration::from_secs(5)).await,
                }
            }
            drop(dir);
        });
        Ok(id)
    }
}

// Docker normally supplies these bind mounts via libnetwork. CRIU must be able
// to match the source mount destinations even when the target is offline.
fn offline_network_files(root: &Path) -> std::io::Result<tempfile::TempDir> {
    std::fs::create_dir_all(root)?;
    let files = tempfile::Builder::new()
        .prefix("offline-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(root.canonicalize()?)?;
    for (name, contents) in [
        ("hosts", "127.0.0.1 localhost\n::1 localhost\n"),
        ("hostname", "localhost\n"),
        ("resolv.conf", ""),
    ] {
        let path = files.path().join(name);
        std::fs::write(&path, contents)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444))?;
    }
    Ok(files)
}

fn valid_checkpoint_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// CRIU standalone dumps consist of regular files. Both the extraction root and
/// the unique staging directory are private; never follow links from an artifact.
fn stage_checkpoint(source: &Path, parent: &Path) -> std::io::Result<tempfile::TempDir> {
    if !source.symlink_metadata()?.is_dir() {
        return Err(std::io::Error::other("checkpoint is not a directory"));
    }
    let staged = tempfile::Builder::new()
        .prefix("trogon-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            return Err(std::io::Error::other("unexpected entry in checkpoint directory"));
        }
        let mut input = std::fs::File::open(entry.path())?;
        let mut output = std::fs::File::create_new(staged.path().join(entry.file_name()))?;
        std::io::copy(&mut input, &mut output)?;
    }
    Ok(staged)
}
