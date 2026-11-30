use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use aws_lc_rs::digest::{Context as DigestContext, SHA256};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::os::unix::fs::MetadataExt;
use trogon_sandbox_contract::{
    Digest, GuestArchitecture, GuestExecutionMode, GuestOs, GuestRuntime, NetworkPolicy, OciImageRef, PlatformOptions,
    ProviderDispatchPayload, SandboxImage, WorkspaceSource,
};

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

pub const MAX_MANIFEST_BYTES: u64 = 65_536;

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
}

impl WorkspaceShare {
    pub fn load_grants(path: &Path) -> Result<Vec<Self>> {
        let mut grants: Vec<Self> = read_config(path)?;
        let base = path.parent().context("missing grant file directory")?;
        for grant in &mut grants {
            grant.resolve_directory(base)?;
        }
        Ok(grants)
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
}

pub(crate) struct LaunchResources<'a> {
    pub cpus: u32,
    pub metal: bool,
    pub share: Option<(&'a Path, bool)>,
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
    pub boot_args: String,
    pub max_memory_mib: std::num::NonZeroU32,
    pub max_cpus: std::num::NonZeroU32,
    pub startup_seconds: std::num::NonZeroU32,
    #[serde(default)]
    pub structured_file_ops: bool,
    #[serde(default)]
    pub application_preview: bool,
    #[serde(default)]
    pub metal: bool,
    #[serde(skip)]
    disk_capacity_mib: Option<std::num::NonZeroU32>,
}

impl Manifest {
    pub(crate) fn snapshot_compatibility(&self) -> Result<String> {
        let record = serde_json::to_vec(&(
            "darwin-vz-cold-v1",
            crate::snapshot_custody::host_identity()?,
            &self.image,
            &self.host.digest,
            &self.kernel.digest,
            &self.initrd.digest,
            &self.disk.digest,
            &self.boot_args,
        ))?;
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
        for asset in [&mut this.host, &mut this.kernel, &mut this.initrd, &mut this.disk] {
            asset.verify(parent)?;
        }
        ensure!(
            this.shares.is_empty() || cfg!(all(target_os = "macos", target_arch = "aarch64")),
            "workspace shares require Apple Silicon macOS"
        );
        ensure!(
            !this.metal || cfg!(all(target_os = "macos", target_arch = "aarch64")),
            "Metal requires Apple Silicon macOS"
        );
        for grant in &mut this.shares {
            grant.resolve_directory(parent)?;
        }
        let bytes = this.disk.path.metadata()?.len();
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
        }
    }

    pub fn guest(&self) -> GuestRuntime {
        GuestRuntime {
            os: GuestOs::Darwin,
            accelerator: self.metal.then_some(trogon_sandbox_contract::GuestAccelerator::Metal),
            architecture: GuestArchitecture::Arm64,
            execution_mode: GuestExecutionMode::Native,
        }
    }

    pub fn validate(&self, payload: &ProviderDispatchPayload) -> Result<LaunchResources<'_>> {
        for asset in [&self.host, &self.kernel, &self.initrd, &self.disk] {
            asset.check_identity()?;
        }
        let request = &payload.request;
        let spec = &request.spec;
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
        ensure!(
            matches!(spec.network_policy(), None | Some(NetworkPolicy::DenyAll)),
            "unsupported guest network policy"
        );
        let share = match spec.workspace() {
            WorkspaceSource::Empty(_) => None,
            WorkspaceSource::HostMount { path, access } => {
                let grant = self
                    .shares
                    .iter()
                    .find(|g| {
                        g.tenant == request.tenant
                            && g.directory == Path::new(path)
                            && (access.is_read_only() || g.writable)
                    })
                    .context("no workspace grant for this tenant, directory and access")?;
                ensure!(
                    grant.directory.canonicalize()? == grant.directory,
                    "workspace grant path changed"
                );
                Some((grant.directory.as_path(), !access.is_read_only()))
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
            share,
        })
    }
}

#[cfg(all(test, target_os = "macos"))]
mod snapshot_compatibility_tests {
    use super::*;
    use crate::snapshot_custody::{Capture, ColdDiskSnapshots, Store};
    use std::os::unix::fs::PermissionsExt;
    use trogon_sandbox_contract::{LeaseId, TenantId, WorkerId};

    #[test]
    fn retained_snapshots_reject_changed_verified_boot_compatibility_before_restore_effects() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let artifact = |name: &str| -> Result<serde_json::Value> {
            let path = directory.path().join(name);
            std::fs::write(&path, name.as_bytes())?;
            Ok(serde_json::json!({"path":path,"digest":digest_boot_file(&path)?}))
        };
        let baseline = serde_json::json!({
            "host":artifact("host")?, "kernel":artifact("kernel")?,
            "initrd":artifact("initrd")?, "disk":artifact("disk")?,
            "image":{"registry":"registry.example.test","repository":"guest",
                "digest":digest_boot_file(&directory.path().join("disk"))?},
            "boot_args":"console=hvc0", "max_cpus":1, "max_memory_mib":512,
            "startup_seconds":30, "cold_disk_snapshots":{}
        });
        let manifest_path = directory.path().join("manifest.json");
        let compatibility = |manifest: &serde_json::Value| -> Result<String> {
            std::fs::write(&manifest_path, serde_json::to_vec(manifest)?)?;
            Manifest::read_verified(&manifest_path)?.snapshot_compatibility()
        };
        let original = compatibility(&baseline)?;
        let store = Store::new(directory.path())?;
        let tenant = TenantId::new("snapshot-owner")?;
        let worker = WorkerId::new("snapshot-worker")?;
        let capture = Capture::new(
            &tenant,
            &worker,
            &LeaseId::new("parent"),
            "checkpoint",
            original.clone(),
        )?;
        let disk = directory.path().join("captured-disk");
        std::fs::write(&disk, b"retained marker")?;
        std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
        let receipt = store.publish(capture, &disk, ColdDiskSnapshots::default())?;
        let destination = directory.path().join("baseline-restore");
        store.restore(&tenant, &worker, &receipt.reference, &original, &destination)?;
        assert_eq!(std::fs::read(&destination)?, b"retained marker");

        for field in ["host", "kernel", "initrd", "disk", "image", "boot_args"] {
            let mut changed = baseline.clone();
            match field {
                "image" => changed["image"]["digest"] = artifact("changed-image")?["digest"].clone(),
                "boot_args" => changed["boot_args"] = serde_json::json!("console=hvc0 debug=1"),
                field => {
                    let path = directory.path().join(field);
                    std::fs::write(&path, format!("changed-{field}"))?;
                    changed[field]["digest"] = serde_json::json!(digest_boot_file(&path)?);
                }
            }
            let incompatible = compatibility(&changed)?;
            if matches!(field, "host" | "kernel" | "initrd" | "disk") {
                std::fs::write(directory.path().join(field), field.as_bytes())?;
            }
            assert_eq!(compatibility(&baseline)?, original);
            assert_ne!(incompatible, original, "{field} must enter the compatibility digest");
            let destination = directory.path().join(format!("refused-{field}"));
            assert!(
                store
                    .restore(&tenant, &worker, &receipt.reference, &incompatible, &destination)
                    .is_err(),
                "retained snapshot accepted changed {field}"
            );
            assert!(!destination.exists(), "refused {field} restore created a destination");
        }
        for accelerator in ["hvf", "kvm", "tcg"] {
            let mut changed = baseline.clone();
            changed["qemu_accelerator"] = serde_json::json!(accelerator);
            std::fs::write(&manifest_path, serde_json::to_vec(&changed)?)?;
            assert!(
                Manifest::read_verified(&manifest_path).is_err(),
                "cold snapshots accepted the {accelerator} backend"
            );
        }
        Ok(())
    }
}
