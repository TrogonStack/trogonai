use std::fs::{File, OpenOptions};
use std::io;
use std::num::NonZeroU16;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdout, Command};
use tokio::sync::{Mutex, OnceCell};
use trogon_sandbox_actor_agent::BindLeaseRequest;
use trogon_sandbox_contract::{
    DARWIN_GIT_FETCH_ENDPOINT, DARWIN_GIT_PUSH_ENDPOINT, DARWIN_MODEL_RELAY_ENDPOINT, GuestRuntime, LeaseId,
    NativeSnapshotReceipt, NativeSnapshotRef, ProviderDispatchPayload, SandboxImage, TenantId, WorkerId,
};

use crate::GuestControl;
use crate::credentials::LeaseCredentials;
use crate::manifest::Manifest;
use crate::snapshot_custody::{Capture, ColdDiskSnapshots, Store, private_dir};

use crate::constants::LEASE_PREFIX;

mod host_capture;
#[cfg(test)]
mod host_process_tests;
pub(crate) mod host_publication;
pub(crate) mod host_restore;

pub struct DarwinRuntime {
    manifest: Manifest,
    backend: OnceCell<crate::preflight::Backend>,
    directory: PathBuf,
    _state_lock: File,
    snapshots: Store,
}

impl DarwinRuntime {
    pub async fn from_manifest(path: &Path, state_root: &Path) -> Result<Self> {
        let manifest = Manifest::load(path).await?;
        let directory = state_root.join("darwin-guests");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&directory)?;
        let metadata = directory.symlink_metadata()?;
        ensure!(
            metadata.is_dir() && metadata.permissions().mode() & 0o077 == 0,
            "guest state directory must be private"
        );
        let state_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(directory.join("worker.lock"))?;
        FileExt::try_lock_exclusive(&state_lock).context("another worker owns this guest state directory")?;
        let snapshots = Store::new(&directory)?;
        Ok(Self {
            manifest,
            backend: OnceCell::new(),
            directory,
            _state_lock: state_lock,
            snapshots,
        })
    }

    /// Check the pinned boot assets and host without opening worker or lease state.
    pub async fn preflight_manifest(path: &Path) -> Result<()> {
        let manifest = Manifest::load(path).await?;
        crate::preflight::check(&manifest).await?;
        Ok(())
    }

    pub async fn preflight(&self) -> Result<()> {
        self.backend().await.map(|_| ())
    }

    async fn backend(&self) -> Result<crate::preflight::Backend> {
        self.backend
            .get_or_try_init(|| crate::preflight::check(&self.manifest))
            .await
            .copied()
    }

    pub fn image(&self) -> &trogon_sandbox_contract::OciImageRef {
        &self.manifest.image
    }

    pub fn boot_profile(&self) -> trogon_sandbox_contract::GuestBootProfile {
        self.manifest.boot_profile()
    }

    pub fn verify_workspace_pool(&self, tenant: &TenantId, root: &Path, paths: &[PathBuf]) -> Result<()> {
        self.manifest.verify_workspace_pool(tenant, root, paths)
    }

    pub fn guest(&self) -> GuestRuntime {
        self.manifest.guest()
    }

    pub fn enforces_cpu_time_limit(&self) -> bool {
        cfg!(any(target_os = "linux", target_os = "macos"))
            && matches!(self.backend.get(), Some(crate::preflight::Backend::Wasmtime))
    }

    pub fn supports_file_ops(&self) -> bool {
        self.manifest.structured_file_ops
    }

    pub fn supports_application_preview(&self) -> bool {
        self.manifest.application_preview
    }

    pub fn supports_cold_snapshots(&self) -> bool {
        self.manifest.cold_disk_snapshots.is_some()
            && (self.manifest.module.is_some()
                && matches!(self.backend.get(), Some(crate::preflight::Backend::Wasmtime))
                || self.manifest.module.is_none() && cfg!(all(target_os = "macos", target_arch = "aarch64")))
    }

    pub async fn delete_snapshot(
        &self,
        tenant: &TenantId,
        reference: &NativeSnapshotRef,
        worker: &WorkerId,
    ) -> Result<bool> {
        let (store, tenant, reference, worker) = (
            self.snapshots.clone(),
            tenant.clone(),
            reference.clone(),
            worker.clone(),
        );
        tokio::task::spawn_blocking(move || store.delete(&tenant, &worker, &reference)).await?
    }

    pub async fn expire_snapshots(&self) -> Result<()> {
        let store = self.snapshots.clone();
        tokio::task::spawn_blocking(move || store.expire()).await?
    }

    /// The worker must exclusively own this state root during recovery and service.
    pub async fn recover(&self) -> Result<()> {
        self.expire_snapshots().await?;
        let directory = self.directory.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            for entry in std::fs::read_dir(directory)? {
                let entry = entry?;
                if !entry.file_name().to_string_lossy().starts_with(LEASE_PREFIX) {
                    continue;
                }
                ensure!(entry.file_type()?.is_dir(), "invalid guest state entry");
                let path = entry.path();
                let lock = match OpenOptions::new().read(true).write(true).open(path.join("owner.lock")) {
                    Ok(file) => Some(file),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e.into()),
                };
                if let Some(file) = &lock {
                    FileExt::try_lock_exclusive(file).context("a supervised guest still holds its lease")?;
                }
                std::fs::remove_dir_all(path)?;
            }
            Ok(())
        })
        .await?
    }

    pub async fn launch(&self, payload: &ProviderDispatchPayload) -> Result<DarwinLease> {
        self.launch_cancellable(payload, &tokio_util::sync::CancellationToken::new())
            .await
    }

    pub async fn launch_cancellable(
        &self,
        payload: &ProviderDispatchPayload,
        stop: &tokio_util::sync::CancellationToken,
    ) -> Result<DarwinLease> {
        self.launch_workspace(payload, stop, None).await
    }

    pub async fn launch_workspace(
        &self,
        payload: &ProviderDispatchPayload,
        stop: &tokio_util::sync::CancellationToken,
        index: Option<&trogon_sandbox_actor_agent::WorkspaceIndexWitness>,
    ) -> Result<DarwinLease> {
        ensure!(!stop.is_cancelled(), "guest allocation cancelled");
        let spec = &payload.request.spec;
        let resources = self.manifest.validate(payload)?;
        let preparation = match (index, &resources.share, &payload.target) {
            (Some(index), Some((_, access)), Some(target)) if !access.is_read_only() => {
                Some(trogon_sandbox_actor_agent::PrepareWorkspace {
                    scope: trogon_sandbox_actor_agent::WorkspacePreparationScope {
                        lease_id: payload.lease_id.clone(),
                        attempt_id: target.attempt_id.clone(),
                        reservation: payload.request.idempotency_key.clone(),
                    },
                    index,
                })
            }
            _ => None,
        };
        let backend = self.backend().await?;
        ensure!(
            self.enforces_cpu_time_limit()
                || !payload
                    .request
                    .required_capabilities
                    .as_ref()
                    .is_some_and(|req| req.needs_cpu_time_limit.is_required()),
            "this execution backend cannot guarantee a cumulative CPU time limit"
        );
        let keys = LeaseCredentials::generate()?;
        let mut dir = tempfile::Builder::new()
            .prefix(LEASE_PREFIX)
            .tempdir_in(&self.directory)?;
        let mut lock = private_file(&dir.path().join("owner.lock"))?;
        FileExt::lock_shared(&lock)?;
        let control_disk = dir.path().join("boot-control.img");
        let mut disk = private_file(&control_disk)?;
        keys.disk.write_to(&mut disk)?;
        disk.sync_all()?;
        drop(disk);
        let m = &self.manifest;
        let compatibility = if self.supports_cold_snapshots() {
            m.snapshot_compatibility()?
        } else {
            String::new()
        };
        let restore_disk = dir.path().join("restore.img");
        let boot_disk = if let SandboxImage::NativeSnapshot { reference } = spec.image() {
            ensure!(
                self.supports_cold_snapshots() && resources.share.is_none() && !resources.metal,
                "cold restore is unavailable with this configuration"
            );
            let target = payload
                .target
                .as_ref()
                .context("cold restore requires targeted dispatch")?;
            (dir, lock) = host_restore::Restore::new(
                &self.snapshots,
                &payload.request.tenant,
                &target.worker_id,
                reference,
                &compatibility,
            )
            .prepare(backend, dir, lock, stop)
            .await?;
            if m.module.is_some() {
                &m.disk.path
            } else {
                &restore_disk
            }
        } else {
            &m.disk.path
        };
        let capture = match (
            self.supports_cold_snapshots() && !resources.metal,
            m.cold_disk_snapshots,
            payload.target.as_ref(),
            resources.share.is_some()
                || resources.model_relay_port.is_some()
                || resources.git_fetch_socket.is_some()
                || resources.git_push_socket.is_some(),
        ) {
            (true, Some(policy), Some(target), false) => {
                let staging = dir.path().join("capture");
                private_dir(&staging)?;
                Some(SnapshotSource {
                    store: self.snapshots.clone(),
                    staging,
                    policy,
                    tenant: payload.request.tenant.clone(),
                    worker: target.worker_id.clone(),
                    lease: payload.lease_id.clone(),
                    compatibility,
                })
            }
            _ => None,
        };
        let mut host = Command::new(&m.host.path);
        host.arg("--kernel")
            .arg(&m.kernel.path)
            .arg("--initrd")
            .arg(&m.initrd.path)
            .arg("--disk")
            .arg(boot_disk)
            .arg("--boot-args")
            .arg(&m.boot_args)
            .arg("--cpus")
            .arg(resources.cpus.to_string())
            .arg("--memory-mib")
            .arg(spec.memory_mib().to_string())
            .arg("--state-dir")
            .arg(dir.path())
            .arg("--control-disk")
            .arg(control_disk);
        if let (Some(module), Some(digest)) = (&m.module, &m.packed_disk_digest) {
            let snapshot =
                matches!(spec.image(), SandboxImage::NativeSnapshot { .. }).then_some(restore_disk.as_path());
            m.configure_wasm_restore(&mut host, snapshot);
            host.arg("--module")
                .arg(&module.path)
                .arg("--disk-sha256")
                .arg(digest.hex());
        }
        if resources.metal {
            host.arg("--metal");
        }
        if let Some(source) = &capture {
            host.arg("--snapshot-dir").arg(&source.staging);
        }
        if resources.model_relay_port.is_some()
            || resources.git_fetch_socket.is_some()
            || resources.git_push_socket.is_some()
        {
            host.arg("--host-ipv4")
                .arg(DARWIN_MODEL_RELAY_ENDPOINT.ip().to_string());
        }
        if let Some(port) = resources.model_relay_port {
            host.arg("--model-relay-guest-port")
                .arg(DARWIN_MODEL_RELAY_ENDPOINT.port().to_string())
                .arg("--model-relay-host-port")
                .arg(port.to_string());
        }
        if let Some(path) = &resources.git_fetch_socket {
            host.arg("--git-fetch-relay-socket")
                .arg(path)
                .arg("--git-fetch-relay-port")
                .arg(DARWIN_GIT_FETCH_ENDPOINT.port().to_string());
        }
        if let Some(path) = &resources.git_push_socket {
            host.arg("--git-push-relay-socket")
                .arg(path)
                .arg("--git-push-relay-port")
                .arg(DARWIN_GIT_PUSH_ENDPOINT.port().to_string());
        }
        if let Some((directory, access)) = &resources.share {
            let (device, inode) = directory.identity()?;
            host.arg("--share-dir")
                .arg(directory.path())
                .arg("--share-device")
                .arg(device.to_string())
                .arg("--share-inode")
                .arg(inode.to_string());
            if !access.is_read_only() {
                host.arg("--share-writable");
            }
        }
        ensure!(!stop.is_cancelled(), "guest allocation cancelled");
        let mut child = host
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().context("host stdout missing")?;
        let (outcome, cpu_stop) = tokio::sync::watch::channel(None);
        let mut process = HostProcess {
            cpu_stop,
            budget: None,
            child: Some(Arc::new(Mutex::new(child))),
            dir: Some(dir.keep()),
            lock: Some(lock),
            events: None,
        };
        match crate::cpu_budget::supervise(
            backend,
            process.child.as_ref().context("guest host missing")?.clone(),
            Duration::from_secs(u64::from(spec.cpu_seconds().get())),
            outcome,
        )
        .await
        {
            Ok(budget) => process.budget = budget,
            Err(error) => {
                process
                    .stop()
                    .await
                    .context("failed to reclaim unsupervised guest host")?;
                return Err(error.context(crate::CpuStop::AccountingLost));
            }
        }
        let startup_budget = process.capture_budget();
        let startup = async {
            let mut line = Vec::new();
            let mut events = BufReader::new(stdout);
            (&mut events).take(4097).read_until(b'\n', &mut line).await?;
            ensure!(
                line.len() <= 4096 && line.last() == Some(&b'\n'),
                "invalid host startup event"
            );
            let HostEvent::Running { control_port } = serde_json::from_slice(&line)?;
            if capture.is_some() {
                process.events = Some(events);
            } else {
                tokio::spawn(async move {
                    let _ = tokio::io::copy(&mut events, &mut tokio::io::sink()).await;
                });
            }
            let guest = GuestControl::new(control_port, &keys, backend)?;
            let binding = BindLeaseRequest {
                lease_id: payload.lease_id.clone(),
                entropy_seed: None,
                env: spec.env().clone(),
                working_dir: spec
                    .working_dir()
                    .or(resources.share.as_ref().map(|_| "/workspace"))
                    .map(str::to_owned),
                exposed_port: None,
            };
            let mut preparation = preparation.as_ref();
            let mut workspace_mounted = false;
            loop {
                let child = process.child.as_ref().context("guest host exited")?;
                if let Some(status) = child.lock().await.try_wait()? {
                    bail!("guest host exited during boot with {status}");
                }
                if let Some(request) = preparation {
                    match guest.prepare_workspace(request).await {
                        Ok(mounted) => {
                            workspace_mounted = mounted;
                            preparation = None;
                        }
                        Err(error)
                            if error
                                .downcast_ref::<reqwest::Error>()
                                .is_some_and(reqwest::Error::is_connect) =>
                        {
                            tokio::time::sleep(Duration::from_millis(200)).await;
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
                match guest.bind(&binding).await {
                    Ok(()) => {
                        if self.supports_application_preview() {
                            guest
                                .declare_application_ports(&binding.lease_id, spec.exposed_ports())
                                .await?;
                        }
                        if resources.share.is_some() && !workspace_mounted {
                            guest.mount_workspace(&payload.lease_id).await?;
                        }
                        if self.supports_file_ops() {
                            let stat = trogon_sandbox_contract::FileOpRequest {
                                lease_id: payload.lease_id.clone(),
                                as_user: None,
                                op: trogon_sandbox_contract::FileOp::Stat { path: ".".to_owned() },
                            };
                            ensure!(
                                matches!(
                                    guest.file_op(&stat).await?,
                                    trogon_sandbox_contract::FileOpResponse::Stat { .. }
                                ),
                                "guest does not support structured operations in its working directory"
                            );
                        }
                        ensure!(!process.budget_ended(), "guest CPU supervision ended during bind");
                        return Ok(guest);
                    }
                    Err(e)
                        if e.downcast_ref::<reqwest::Error>().is_some_and(|e| {
                            e.is_connect() || e.is_timeout() || e.is_request() && e.status().is_none()
                        }) =>
                    {
                        tokio::time::sleep(Duration::from_millis(200)).await;
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let bound = startup_budget
            .run(async {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => Err(anyhow::anyhow!("guest allocation cancelled")),
                    result = tokio::time::timeout(Duration::from_secs(u64::from(m.startup_seconds.get())), startup) =>
                        result.context("guest failed to bind before its boot deadline").and_then(|v| v),
                }
            })
            .await;
        match bound {
            Ok(control) => Ok(DarwinLease {
                process,
                control,
                capture,
            }),
            Err(error) => {
                process
                    .stop()
                    .await
                    .context("failed to reclaim guest after unsuccessful launch")?;
                Err(error)
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum HostEvent {
    Running { control_port: NonZeroU16 },
}

fn private_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .read(true)
        .mode(0o600)
        .open(path)
}

struct HostProcess {
    cpu_stop: tokio::sync::watch::Receiver<Option<crate::CpuStop>>,
    budget: Option<tokio::task::JoinHandle<()>>,
    child: Option<Arc<Mutex<Child>>>,
    dir: Option<PathBuf>,
    lock: Option<File>,
    events: Option<BufReader<ChildStdout>>,
}

impl HostProcess {
    fn budget_ended(&self) -> bool {
        self.budget.as_ref().is_some_and(tokio::task::JoinHandle::is_finished)
    }
    fn capture_budget(&self) -> crate::cpu_budget::CaptureBudget {
        crate::cpu_budget::CaptureBudget::new(self.budget.as_ref().map(|_| self.cpu_stop.clone()))
    }
    async fn stop(&mut self) -> Result<()> {
        let supervised = self.budget.is_some();
        if let Some(child) = &self.child {
            let mut child = child.lock().await;
            drop(child.stdin.take());
            let grace = if supervised {
                Duration::from_millis(250)
            } else {
                Duration::from_secs(5)
            };
            if tokio::time::timeout(grace, child.wait()).await.is_err() {
                child.kill().await?;
            }
            child.wait().await?;
        }
        if let Some(task) = self.budget.take() {
            task.abort();
        }
        self.child.take();
        if let Some(dir) = &self.dir {
            tokio::fs::remove_dir_all(dir).await?;
            self.dir.take();
        }
        self.lock.take();
        Ok(())
    }
}

impl Drop for HostProcess {
    fn drop(&mut self) {
        if let Some(task) = self.budget.take() {
            task.abort();
        }
        if let Some(child) = self.child.take() {
            if let Ok(mut child) = child.try_lock() {
                drop(child.stdin.take());
                let _ = child.start_kill();
            }
            let path = self.dir.take();
            let lock = self.lock.take();
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let mut child = child.lock().await;
                    let _ = child.start_kill();
                    if child.wait().await.is_ok()
                        && let Some(path) = path
                    {
                        let _ = tokio::fs::remove_dir_all(path).await;
                    }
                    drop(lock);
                });
            }
        }
    }
}

pub struct DarwinLease {
    process: HostProcess,
    control: GuestControl,
    capture: Option<SnapshotSource>,
}

struct SnapshotSource {
    store: Store,
    staging: PathBuf,
    policy: ColdDiskSnapshots,
    tenant: TenantId,
    worker: WorkerId,
    lease: LeaseId,
    compatibility: String,
}

impl DarwinLease {
    pub fn cpu_cleanup_required(&self) -> bool {
        self.process.budget_ended()
    }
    pub fn cpu_stop(&self) -> Option<crate::CpuStop> {
        (*self.process.cpu_stop.borrow())
            .or_else(|| self.process.budget_ended().then_some(crate::CpuStop::AccountingLost))
    }
    pub async fn snapshot(&mut self, name: &str) -> Result<NativeSnapshotReceipt> {
        let budget = self.process.capture_budget();
        budget.check()?;
        let source = self
            .capture
            .as_ref()
            .context("cold disk capture is unavailable for this lease")?;
        let capture = Capture::new(
            &source.tenant,
            &source.worker,
            &source.lease,
            name,
            source.compatibility.clone(),
        )?;
        if let Some(receipt) = host_publication::existing(&source.store, &capture, &budget).await? {
            return Ok(receipt);
        }
        let _gate = budget.run(self.control.quiesce()).await?;
        let id = capture.disk_id();
        let mut request =
            serde_json::to_vec(&crate::snapshot_request::SnapshotRequest::Snapshot { id, guest_synced: true })?;
        request.push(b'\n');
        let child = self.process.child.as_ref().context("host exited")?;
        let events = self.process.events.as_mut().context("host receipt pipe closed")?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(90);
        host_capture::request(child, events, id, &request, &budget, deadline).await?;
        budget.check()?;
        let path = source.staging.join(format!("{id}.img"));
        host_publication::publish(source.store.clone(), capture, path, source.policy, &budget).await
    }
    pub fn control(&self) -> &GuestControl {
        &self.control
    }
    pub async fn stop(&mut self) -> Result<()> {
        self.process.stop().await
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
#[path = "host_compatibility_tests.rs"]
mod host_compatibility_tests;
