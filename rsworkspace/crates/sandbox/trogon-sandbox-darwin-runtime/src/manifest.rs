use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fs::File;
use std::io::Read;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use aws_lc_rs::digest::{Context as DigestContext, SHA256};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::os::unix::fs::MetadataExt;
use trogon_sandbox_contract::{
    DarwinGuestRelays, Digest, GitCredentialOperation, GuestArchitecture, GuestExecutionMode, GuestOs, GuestRuntime,
    HostMountAccess, LeaseAttemptIdentity, NetworkPolicy, OciImageRef, PlatformOptions, ProviderDispatchPayload,
    ProviderKind, SandboxImage, TenantId, WorkspaceSource,
};

use crate::git_relay::GitRelay;
use crate::model_relay::ModelRelay;
use crate::workspace_directory::WorkspaceDirectory;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Artifact {
    pub path: PathBuf,
    digest: Digest,
    #[serde(skip)]
    identity: Option<FileIdentity>,
}

#[derive(Eq, PartialEq)]
struct FileIdentity {
    device: u64,
    inode: u64,
    length: u64,
    change_seconds: i64,
    change_nanos: i64,
}

impl From<std::fs::Metadata> for FileIdentity {
    fn from(value: std::fs::Metadata) -> Self {
        Self {
            device: value.dev(),
            inode: value.ino(),
            length: value.len(),
            change_seconds: value.ctime(),
            change_nanos: value.ctime_nsec(),
        }
    }
}

/// Hashes the complete bytes of a boot file, including logical zeroes in sparse disks.
pub fn digest_boot_file(path: &Path) -> Result<Digest> {
    digest_file(File::open(path)?)
}

fn digest_file(mut file: File) -> Result<Digest> {
    ensure!(file.metadata()?.is_file(), "expected a regular boot artifact");
    let mut hash = DigestContext::new(&SHA256);
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(Digest::from_sha256(hash.finish().as_ref().try_into()?))
}

/// Check the operator-owned input before pinning it or admitting a templated worker.
pub fn validate_ram_template(path: &Path, boot_args: &str) -> Result<()> {
    ensure!(
        boot_args.split_ascii_whitespace().any(|arg| arg == "-trgclone"),
        "RAM templates require -trgclone"
    );
    let metadata = path.metadata()?;
    ensure!(
        metadata.is_file() && metadata.uid() == unsafe { libc::geteuid() } && metadata.mode() & 0o077 == 0,
        "RAM templates must be private regular files owned by the current user"
    );
    Ok(())
}

impl Artifact {
    fn check_identity(&self) -> Result<()> {
        ensure!(
            self.identity.as_ref() == Some(&FileIdentity::from(self.path.metadata()?)),
            "verified boot artifact changed; reload the manifest"
        );
        Ok(())
    }

    fn verify(&mut self, base: &Path) -> Result<()> {
        self.path = base.join(&self.path).canonicalize()?;
        let file = File::open(&self.path)?;
        ensure!(file.metadata()?.is_file(), "expected a regular boot artifact");
        self.identity = Some(file.metadata()?.into());
        ensure!(
            digest_file(file)? == self.digest,
            "boot artifact digest mismatch for {}",
            self.path.display()
        );
        self.check_identity()
    }
}

use crate::constants::MAX_MANIFEST_BYTES;

fn read_config<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= MAX_MANIFEST_BYTES, "manifest is too large");
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceShare {
    tenant: trogon_sandbox_contract::TenantId,
    directory: PathBuf,
    #[serde(default)]
    writable: bool,
    #[serde(skip)]
    parent: Option<Arc<WorkspaceDirectory>>,
}

impl WorkspaceShare {
    pub fn load_grants(path: &Path) -> Result<Vec<Self>> {
        let mut grants: Vec<Self> = read_config(path)?;
        let base = path.parent().context("missing grant file directory")?;
        Self::resolve_grants(&mut grants, base)?;
        Ok(grants)
    }

    fn resolve_grants(grants: &mut [Self], base: &Path) -> Result<()> {
        let mut parents: HashMap<PathBuf, Arc<WorkspaceDirectory>> = HashMap::new();
        let mut writable = HashSet::new();
        for grant in grants.iter_mut() {
            grant.resolve_directory(base)?;
            let parent = grant
                .directory
                .parent()
                .context("workspace grant requires a directory parent")?;
            let pinned = match parents.entry(parent.to_owned()) {
                Entry::Occupied(entry) => Arc::clone(entry.get()),
                Entry::Vacant(entry) => Arc::clone(entry.insert(Arc::new(WorkspaceDirectory::open(parent)?))),
            };
            grant.parent = Some(pinned);
            if grant.writable {
                writable.insert(WorkspaceDirectory::open(&grant.directory)?.identity()?);
            }
        }
        if !writable.is_empty() {
            for grant in grants {
                for ancestor in grant.directory.ancestors().skip(1) {
                    let metadata = ancestor.metadata()?;
                    ensure!(
                        !writable.contains(&(metadata.dev(), metadata.ino())),
                        "writable workspace grant contains another grant"
                    );
                }
            }
        }
        Ok(())
    }

    fn resolve_directory(&mut self, base: &Path) -> Result<()> {
        ensure!(
            !self.directory.as_os_str().is_empty(),
            "workspace grant requires a directory"
        );
        self.directory = base.join(&self.directory).canonicalize()?;
        ensure!(
            self.directory.to_str().is_some(),
            "workspace grants require UTF-8 paths"
        );
        ensure!(self.directory.is_dir(), "workspace grant must name a directory");
        Ok(())
    }

    fn lock_directory(&self) -> Result<WorkspaceDirectory> {
        self.parent
            .as_ref()
            .context("workspace grant parent is unverified")?
            .lock_child(&self.directory)
            .context("unable to bind workspace to the granted directory")
    }
}

pub(crate) struct LaunchResources {
    pub cpus: u32,
    pub metal: bool,
    pub share: Option<(WorkspaceDirectory, HostMountAccess)>,
    pub model_relay_port: Option<NonZeroU16>,
    pub git_fetch_socket: Option<PathBuf>,
    pub git_push_socket: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Manifest {
    #[serde(default)]
    pub(crate) cold_disk_snapshots: Option<crate::snapshot_custody::ColdDiskSnapshots>,
    #[serde(default)]
    shares: Vec<WorkspaceShare>,
    pub image: OciImageRef,
    pub host: Artifact,
    pub kernel: Artifact,
    pub initrd: Artifact,
    pub disk: Artifact,
    pub module: Option<Artifact>,
    ram_template: Option<Artifact>,
    pub packed_disk_digest: Option<Digest>,
    pub boot_args: String,
    pub max_memory_mib: std::num::NonZeroU32,
    pub max_cpus: std::num::NonZeroU32,
    pub startup_seconds: std::num::NonZeroU32,
    #[serde(default)]
    pub structured_file_ops: bool,
    #[serde(default)]
    pub application_preview: bool,
    #[serde(default)]
    pub(crate) model_relay: Option<ModelRelay>,
    #[serde(default)]
    pub(crate) git_relay: Option<GitRelay>,
    #[serde(default)]
    pub metal: bool,
    #[serde(skip)]
    disk_capacity_mib: Option<std::num::NonZeroU32>,
}

impl Manifest {
    pub(crate) fn verify_workspace_pool(&self, tenant: &TenantId, root: &Path, paths: &[PathBuf]) -> Result<()> {
        for grant in &self.shares {
            if grant.directory.starts_with(root) || root.starts_with(&grant.directory) {
                ensure!(
                    &grant.tenant == tenant && grant.writable && paths.contains(&grant.directory),
                    "workspace pool overlaps another manifest grant: {}",
                    grant.directory.display()
                );
            }
        }
        for path in paths {
            ensure!(
                self.shares
                    .iter()
                    .any(|grant| &grant.tenant == tenant && grant.writable && &grant.directory == path),
                "workspace slot requires an exact writable manifest grant: {}",
                path.display()
            );
        }
        Ok(())
    }

    pub(crate) fn configure_wasm_restore(&self, host: &mut tokio::process::Command, disk_snapshot: Option<&Path>) {
        if let Some(disk) = disk_snapshot {
            host.arg("--disk-snapshot").arg(disk);
        } else if let Some(template) = &self.ram_template {
            host.arg("--ram-template")
                .arg(&template.path)
                .arg("--ram-template-sha256")
                .arg(template.digest.hex());
        }
    }

    pub(crate) fn snapshot_compatibility(&self) -> Result<String> {
        let record = if let Some(module) = &self.module {
            serde_json::to_vec(&(
                "wasmtime-cold-disk-v1",
                std::env::consts::OS,
                std::env::consts::ARCH,
                &self.image,
                &self.host.digest,
                &module.digest,
                &self.kernel.digest,
                &self.initrd.digest,
                &self.disk.digest,
                &self.packed_disk_digest,
                &self.boot_args,
            ))?
        } else {
            serde_json::to_vec(&(
                "darwin-vz-cold-v1",
                crate::snapshot_custody::host_identity()?,
                &self.image,
                &self.host.digest,
                &self.kernel.digest,
                &self.initrd.digest,
                &self.disk.digest,
                &self.boot_args,
            ))?
        };
        Ok(hex::encode(aws_lc_rs::digest::digest(&SHA256, &record).as_ref()))
    }
    pub async fn load(path: &Path) -> Result<Self> {
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || Self::read_verified(&path)).await?
    }

    fn read_verified(path: &Path) -> Result<Self> {
        let mut this: Self = read_config(path)?;
        ensure!(
            this.image.digest.is_some() && !this.image.repository.is_empty(),
            "manifest requires a pinned image"
        );
        let parent = path.parent().context("missing manifest directory")?;
        ensure!(
            this.module.is_some() == this.packed_disk_digest.is_some(),
            "Wasm requires a packed disk content digest"
        );
        ensure!(
            this.module.is_none() || (this.max_cpus.get() == 1 && this.max_memory_mib.get() <= 2048),
            "Wasm supports one CPU and at most 2048 MiB"
        );
        if let Some(template) = &mut this.ram_template {
            ensure!(this.module.is_some(), "RAM templates require Wasm");
            template.verify(parent)?;
            validate_ram_template(&template.path, &this.boot_args)?;
        }
        for asset in [&mut this.host, &mut this.kernel, &mut this.initrd, &mut this.disk]
            .into_iter()
            .chain(this.module.iter_mut())
        {
            asset.verify(parent)?;
        }
        ensure!(
            this.shares.is_empty()
                || (this.module.is_none() && cfg!(all(target_os = "macos", target_arch = "aarch64"))),
            "workspace shares require Apple Silicon macOS"
        );
        ensure!(
            !this.metal || (this.module.is_none() && cfg!(all(target_os = "macos", target_arch = "aarch64"))),
            "Metal requires Apple Silicon macOS"
        );
        ensure!(
            this.model_relay.is_none()
                || (this.module.is_none() && cfg!(all(target_os = "macos", target_arch = "aarch64"))),
            "model relay requires Apple Silicon macOS"
        );
        if let Some(relay) = &mut this.git_relay {
            ensure!(
                this.module.is_none() && cfg!(all(target_os = "macos", target_arch = "aarch64")),
                "Git relay requires Apple Silicon macOS"
            );
            relay.resolve_root()?;
        }
        WorkspaceShare::resolve_grants(&mut this.shares, parent)?;
        let bytes = if this.module.is_some() {
            #[derive(Deserialize)]
            struct Geometry {
                #[serde(rename = "totalBytes")]
                total_bytes: u64,
            }
            let file = File::open(&this.disk.path)?;
            ensure!(
                file.metadata()?.len() <= 8 * 1024 * 1024,
                "packed disk manifest is too large"
            );
            serde_json::from_reader::<_, Geometry>(std::io::BufReader::new(file))?.total_bytes
        } else {
            this.disk.path.metadata()?.len()
        };
        if bytes.is_multiple_of(1 << 20) {
            this.disk_capacity_mib = u32::try_from(bytes >> 20).ok().and_then(std::num::NonZeroU32::new);
        }
        Ok(this)
    }

    pub fn boot_profile(&self) -> trogon_sandbox_contract::GuestBootProfile {
        trogon_sandbox_contract::GuestBootProfile {
            image: self.image.clone(),
            max_cpus: self.max_cpus,
            max_memory_mib: self.max_memory_mib,
            disk_mib: self.disk_capacity_mib,
            shares: self
                .shares
                .iter()
                .filter_map(|share| {
                    trogon_sandbox_contract::GuestWorkspaceGrant::for_path(
                        &share.tenant,
                        &share.directory,
                        share.writable,
                    )
                })
                .collect(),
            model_relay: self.model_relay.as_ref().map(ModelRelay::grant),
            git_relay: self.git_relay.as_ref().map(GitRelay::grant),
        }
    }

    pub fn guest(&self) -> GuestRuntime {
        GuestRuntime {
            os: GuestOs::Darwin,
            accelerator: self.metal.then_some(trogon_sandbox_contract::GuestAccelerator::Metal),
            architecture: GuestArchitecture::Arm64,
            execution_mode: if self.module.is_some() {
                GuestExecutionMode::Wasm
            } else {
                GuestExecutionMode::Native
            },
        }
    }

    pub fn validate(&self, payload: &ProviderDispatchPayload) -> Result<LaunchResources> {
        for asset in [&self.host, &self.kernel, &self.initrd, &self.disk]
            .into_iter()
            .chain(self.module.iter())
        {
            asset.check_identity()?;
        }
        let request = &payload.request;
        let spec = &request.spec;
        if let Some(template) = &self.ram_template
            && matches!(spec.image(), SandboxImage::Registry { .. })
        {
            template.check_identity()?;
            ensure!(
                spec.memory_mib() == self.max_memory_mib,
                "RAM template requires the configured memory size"
            );
        }
        ensure!(
            spec.platform().guest.is_some_and(|g| g.matches(self.guest())),
            "guest target mismatch"
        );
        ensure!(
            matches!(spec.image(), SandboxImage::Registry { reference, pull_secret: None } if reference == &self.image)
                || (self.cold_disk_snapshots.is_some() && matches!(spec.image(), SandboxImage::NativeSnapshot { .. })),
            "image is outside the configured allowlist"
        );
        let options = PlatformOptions {
            guest: spec.platform().guest,
            ..Default::default()
        };
        ensure!(spec.platform() == &options, "unsupported platform options");
        let requested_relays = match spec.network_policy() {
            None | Some(NetworkPolicy::DenyAll) => DarwinGuestRelays::default(),
            Some(_) if matches!(spec.image(), SandboxImage::Registry { .. }) => {
                DarwinGuestRelays::requested_by(request).context("unsupported guest network policy")?
            }
            Some(_) => anyhow::bail!("unsupported guest network policy"),
        };
        let model_relay_port = if requested_relays.model {
            let policy = spec
                .network_policy()
                .context("model relay requires an exact network policy")?;
            let relay = self
                .model_relay
                .as_ref()
                .filter(|relay| relay.grant().permits(&request.tenant, policy))
                .context("no model relay grant for this tenant and policy")?;
            Some(relay.host_port)
        } else {
            None
        };
        let (git_fetch_socket, git_push_socket) = if requested_relays.wants_git() {
            ensure!(
                matches!(spec.workspace(), WorkspaceSource::HostMount { .. }),
                "Git relay requires an owned workspace"
            );
            let relay = self
                .git_relay
                .as_ref()
                .context("no configured Git relay for this worker")?;
            let identity = LeaseAttemptIdentity {
                lease_id: payload.lease_id.clone(),
                provider: ProviderKind::DarwinVm,
                target: payload.target.clone().context("Git relay requires targeted dispatch")?,
            };
            (
                requested_relays
                    .git_fetch
                    .then(|| relay.socket(&request.tenant, &identity, GitCredentialOperation::Fetch))
                    .transpose()?,
                requested_relays
                    .git_push
                    .then(|| relay.socket(&request.tenant, &identity, GitCredentialOperation::Push))
                    .transpose()?,
            )
        } else {
            (None, None)
        };
        let share = match spec.workspace() {
            WorkspaceSource::Empty(_) => None,
            WorkspaceSource::HostMount { path, access } => {
                let grant = self
                    .shares
                    .iter()
                    .find(|g| {
                        g.tenant == request.tenant
                            && g.directory.as_os_str() == Path::new(path).as_os_str()
                            && (access.is_read_only() || g.writable)
                    })
                    .context("no workspace grant for this tenant, directory and access")?;
                Some((grant, *access))
            }
            _ => anyhow::bail!("unsupported guest workspace source"),
        };
        ensure!(
            spec.mounts().is_empty()
                && spec.drives().is_empty()
                && payload.resolved_drives.is_empty()
                && request.host_imports.is_empty(),
            "unsupported guest workspace or mount"
        );
        ensure!(
            spec.user().is_none()
                && !spec.privileged().is_granted()
                && spec.fs_policy().is_none()
                && spec.secret_bindings().bindings().is_empty()
                && spec.wasi_capabilities().is_none()
                && spec.snapshot_out().is_none()
                && request.native.is_none(),
            "unsupported guest policy or device"
        );
        ensure!(
            spec.exposed_ports().is_empty()
                || self.application_preview
                    && spec.exposed_ports().len() <= usize::from(trogon_sandbox_actor_agent::MAX_APPLICATION_PORTS)
                    && !spec
                        .exposed_ports()
                        .iter()
                        .copied()
                        .any(trogon_sandbox_actor_agent::reserved_application_port),
            "application preview is disabled or the guest port declaration is invalid"
        );
        ensure!(
            spec.memory_mib() <= self.max_memory_mib
                && spec
                    .disk_mib()
                    .is_none_or(|mib| self.disk_capacity_mib.is_some_and(|limit| limit.get() == mib)),
            "unsupported memory or disk quota"
        );
        let millis = spec.vcpu_millis().unwrap_or(1000);
        ensure!(
            millis > 0 && millis.is_multiple_of(1000) && millis / 1000 <= self.max_cpus.get(),
            "unsupported CPU allocation"
        );
        Ok(LaunchResources {
            cpus: millis / 1000,
            metal: spec
                .platform()
                .guest
                .is_some_and(|guest| guest.accelerator == Some(trogon_sandbox_contract::GuestAccelerator::Metal)),
            share: match share {
                Some((grant, access)) => Some((grant.lock_directory()?, access)),
                None => None,
            },
            model_relay_port,
            git_fetch_socket,
            git_push_socket,
        })
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod model_relay_tests;
#[cfg(all(test, target_os = "macos"))]
mod snapshot_compatibility_tests;

#[cfg(test)]
mod wasm_tests;
