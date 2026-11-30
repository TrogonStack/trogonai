//! Tenant and worker ownership for cold Darwin disk snapshots.
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::num::NonZeroU64;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use aws_lc_rs::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{
    DarwinSnapshotId, LeaseId, NativeSnapshotId, NativeSnapshotReceipt, NativeSnapshotRef, ProviderKind, TenantId,
    WorkerId,
};

#[cfg(target_os = "macos")]
pub(crate) fn host_identity() -> Result<[u8; 16]> {
    unsafe extern "C" {
        fn gethostuuid(id: *mut u8, wait: *const libc::timespec) -> libc::c_int;
    }
    let mut id = [0; 16];
    let timeout = libc::timespec { tv_sec: 1, tv_nsec: 0 };
    // The system writes a 16-byte host UUID, which enters only the private compatibility digest.
    if unsafe { gethostuuid(id.as_mut_ptr(), &timeout) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(id)
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn host_identity() -> Result<[u8; 16]> {
    anyhow::bail!("native cold disk custody requires an Apple virtualization host")
}

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ColdDiskSnapshots {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retention_seconds: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_snapshots_per_tenant: Option<u64>,
    /// Sum of retained logical disk lengths, including sparse regions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_bytes_per_tenant: Option<u64>,
}

#[derive(Clone)]
pub(crate) struct Store {
    directory: PathBuf,
    gate: Arc<Mutex<()>>,
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Capture {
    tenant: TenantId,
    worker: WorkerId,
    lease: LeaseId,
    compatibility: String,
    id: NativeSnapshotId,
    disk_id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: String,
    capture: Capture,
    receipt: NativeSnapshotReceipt,
}

impl Capture {
    pub(crate) fn new(
        tenant: &TenantId,
        worker: &WorkerId,
        lease: &LeaseId,
        name: &str,
        compatibility: String,
    ) -> Result<Self> {
        NativeSnapshotId::new(name)?;
        let disk_id = hex::encode(digest(&SHA256, &serde_json::to_vec(&(tenant, lease, name))?).as_ref());
        let id = NativeSnapshotId::new(format!("{}{disk_id}", DarwinSnapshotId::worker_prefix(worker)))?;
        Ok(Self {
            tenant: tenant.clone(),
            worker: worker.clone(),
            lease: lease.clone(),
            compatibility,
            id,
            disk_id,
        })
    }

    pub(crate) fn disk_id(&self) -> &str {
        &self.disk_id
    }
}

pub(crate) fn private_dir(path: &Path) -> Result<()> {
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e.into()),
    }
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_dir() && meta.permissions().mode() & 0o077 == 0,
        "snapshot directory must be private"
    );
    Ok(())
}

fn now() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

impl Store {
    pub(crate) fn new(state: &Path) -> Result<Self> {
        let directory = state.join("cold-snapshots");
        private_dir(&directory)?;
        Ok(Self {
            directory,
            gate: Arc::new(Mutex::new(())),
        })
    }

    fn read(&self, id: &str) -> Result<Option<Record>> {
        // Only generated, worker-scoped identifiers can reach the filesystem.
        let path = self.directory.join(id).join("receipt.json");
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut bytes = Vec::new();
        file.take(8193).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 8192, "oversized snapshot metadata");
        let record: Record = serde_json::from_slice(&bytes)?;
        ensure!(
            record.capture.id.as_str() == id
                && match record.format.as_str() {
                    "darwin-cold-disk-v1" => record.receipt.reference.id.as_str() == id,
                    "darwin-cold-disk-v2" =>
                        record.receipt.reference.id.as_str() != id
                            && DarwinSnapshotId::capture_key(
                                record.receipt.reference.id.as_str(),
                                &record.capture.worker
                            ) == Some(id),
                    _ => false,
                }
                && record.receipt.reference.provider == ProviderKind::DarwinVm,
            "invalid snapshot metadata"
        );
        Ok(Some(record))
    }

    pub(crate) fn existing(&self, capture: &Capture) -> Result<Option<NativeSnapshotReceipt>> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        let Some(record) = self.read(capture.id.as_str())? else {
            return Ok(None);
        };
        ensure!(
            record.capture == *capture && !record.receipt.reference.is_expired_at(now()?),
            "snapshot conflict or expiry"
        );
        Ok(Some(record.receipt))
    }

    pub(crate) fn publish(
        &self,
        capture: Capture,
        disk: &Path,
        policy: ColdDiskSnapshots,
    ) -> Result<NativeSnapshotReceipt> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        if let Some(record) = self.read(capture.id.as_str())? {
            ensure!(
                record.capture == capture && !record.receipt.reference.is_expired_at(now()?),
                "snapshot conflict or expiry"
            );
            return Ok(record.receipt);
        }
        let meta = disk.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o222 == 0,
            "snapshot disk must be immutable"
        );
        self.check_capacity(&capture.tenant, meta.len(), policy)?;
        let expires_at = match policy.retention_seconds {
            Some(ttl) => Some(now()?.checked_add(ttl.get()).context("snapshot retention overflow")?),
            None => None,
        };
        let mut generation = [0; 12];
        aws_lc_rs::rand::fill(&mut generation)
            .map_err(|_| anyhow::anyhow!("could not generate a snapshot identifier"))?;
        let receipt = NativeSnapshotReceipt {
            reference: NativeSnapshotRef {
                provider: ProviderKind::DarwinVm,
                id: NativeSnapshotId::new(format!("{}.{}", capture.id, hex::encode(generation)))?,
                expires_at,
            },
            bytes: Some(meta.len()),
        };
        let directory = tempfile::Builder::new()
            .prefix(".pending-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.directory)?;
        std::fs::hard_link(disk, directory.path().join("root.img"))?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o400)
            .open(directory.path().join("receipt.json"))?;
        let final_path = self.directory.join(capture.id.as_str());
        serde_json::to_writer(
            &mut file,
            &Record {
                format: "darwin-cold-disk-v2".into(),
                capture,
                receipt: receipt.clone(),
            },
        )?;
        file.sync_all()?;
        File::open(directory.path())?.sync_all()?;
        std::fs::rename(directory.path(), final_path)?;
        File::open(&self.directory)?.sync_all()?;
        Ok(receipt)
    }

    pub(crate) fn restore(
        &self,
        tenant: &TenantId,
        worker: &WorkerId,
        reference: &NativeSnapshotRef,
        compatibility: &str,
        destination: &Path,
    ) -> Result<()> {
        ensure!(reference.provider == ProviderKind::DarwinVm, "unavailable snapshot");
        let key = DarwinSnapshotId::capture_key(reference.id.as_str(), worker).context("unavailable snapshot")?;
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        let record = self.read(key)?.context("unavailable snapshot")?;
        ensure!(
            record.capture.tenant == *tenant
                && record.capture.worker == *worker
                && record.receipt.reference == *reference
                && record.capture.compatibility == compatibility
                && !record.receipt.reference.is_expired_at(now()?),
            "unavailable snapshot"
        );
        let source = self.directory.join(key).join("root.img");
        let meta = source.symlink_metadata()?;
        ensure!(
            meta.is_file() && meta.permissions().mode() & 0o222 == 0 && Some(meta.len()) == record.receipt.bytes,
            "invalid snapshot disk"
        );
        // Retain the immutable inode until this guest has made its own writable copy.
        std::fs::hard_link(source, destination)?;
        Ok(())
    }

    pub(crate) fn delete(&self, tenant: &TenantId, worker: &WorkerId, reference: &NativeSnapshotRef) -> Result<bool> {
        if reference.provider != ProviderKind::DarwinVm {
            return Ok(false);
        }
        let Some(key) = DarwinSnapshotId::capture_key(reference.id.as_str(), worker) else {
            return Ok(false);
        };
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        let Some(record) = self.read(key)? else {
            return Ok(false);
        };
        if record.capture.tenant != *tenant
            || record.capture.worker != *worker
            || record.receipt.reference != *reference
        {
            return Ok(false);
        }
        self.remove(&self.directory.join(key))?;
        Ok(true)
    }

    fn remove(&self, directory: &Path) -> Result<()> {
        let trash = tempfile::Builder::new()
            .prefix(".pending-")
            .tempdir_in(&self.directory)?;
        std::fs::rename(directory, trash.path().join("deleted"))?;
        File::open(&self.directory)?.sync_all()?;
        trash.close()?;
        Ok(())
    }

    pub(crate) fn expire(&self) -> Result<()> {
        self.expire_at(now()?)
    }

    fn expire_at(&self, time: u64) -> Result<()> {
        let _guard = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        self.visit_active(time, |_| Ok(()))
    }

    // The caller holds the store gate through publication or removal of the receipt.
    fn visit_active(&self, time: u64, mut visit: impl FnMut(Record) -> Result<()>) -> Result<()> {
        for entry in std::fs::read_dir(&self.directory)? {
            let entry = entry?;
            ensure!(entry.file_type()?.is_dir(), "invalid snapshot storage entry");
            let name = entry.file_name();
            let name = name.to_str().context("invalid snapshot storage name")?;
            if name.starts_with(".pending-") {
                std::fs::remove_dir_all(entry.path())?;
                continue;
            }
            let id = NativeSnapshotId::new(name)?;
            let record = self.read(id.as_str())?.context("missing snapshot metadata")?;
            if record.receipt.reference.is_expired_at(time) {
                self.remove(&entry.path())?;
            } else {
                visit(record)?;
            }
        }
        Ok(())
    }

    fn check_capacity(&self, tenant: &TenantId, incoming: u64, policy: ColdDiskSnapshots) -> Result<()> {
        if policy.max_snapshots_per_tenant.is_none() && policy.max_bytes_per_tenant.is_none() {
            return Ok(());
        }
        let mut count = 1_u64;
        let mut bytes = incoming;
        self.visit_active(now()?, |record| {
            if &record.capture.tenant == tenant {
                count = count.checked_add(1).context("snapshot count overflow")?;
                bytes = bytes
                    .checked_add(record.receipt.bytes.context("missing snapshot size")?)
                    .context("snapshot byte count overflow")?;
            }
            Ok(())
        })?;
        ensure!(
            policy.max_snapshots_per_tenant.is_none_or(|max| count <= max),
            "tenant snapshot count limit exceeded"
        );
        ensure!(
            policy.max_bytes_per_tenant.is_none_or(|max| bytes <= max),
            "tenant snapshot byte limit exceeded"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custody_limits_are_durable_and_each_tenant_keeps_its_own_allowance() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::new(dir.path())?;
        let disk = dir.path().join("source");
        std::fs::write(&disk, b"four")?;
        std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
        let worker = WorkerId::new("native-a")?;
        let tenant = TenantId::new("first")?;
        let other = TenantId::new("second")?;
        let capture =
            |owner: &TenantId, name| Capture::new(owner, &worker, &LeaseId::new("parent"), name, "boot".into());
        let quota: ColdDiskSnapshots =
            serde_json::from_value(serde_json::json!({"max_snapshots_per_tenant":1,"max_bytes_per_tenant":8}))?;
        let first = capture(&tenant, "first")?;
        let receipt = store.publish(first.clone(), &disk, quota)?;
        assert_eq!(store.publish(first, &disk, quota)?, receipt);
        let reopened = Store::new(dir.path())?;
        let second = capture(&tenant, "second")?;
        assert!(reopened.publish(second.clone(), &disk, quota).is_err());
        let bytes_only = serde_json::from_value(serde_json::json!({"max_bytes_per_tenant":7}))?;
        assert!(reopened.publish(second.clone(), &disk, bytes_only).is_err());
        reopened.publish(capture(&other, "first")?, &disk, quota)?;
        assert!(reopened.delete(&tenant, &worker, &receipt.reference)?);
        reopened.publish(second, &disk, quota)?;
        Ok(())
    }

    #[test]
    fn expiry_reaps_the_receipt_and_disk_and_keeps_unexpired_captures() -> Result<()> {
        let state = tempfile::tempdir()?;
        let store = Store::new(state.path())?;
        let disk = state.path().join("source");
        std::fs::write(&disk, b"image")?;
        std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
        let worker = WorkerId::new("native-a")?;
        let capture = Capture::new(
            &TenantId::new("owner")?,
            &worker,
            &LeaseId::new("parent"),
            "capture",
            "boot".into(),
        )?;
        let receipt = store.publish(
            capture.clone(),
            &disk,
            ColdDiskSnapshots {
                retention_seconds: NonZeroU64::new(20),
                ..Default::default()
            },
        )?;
        let expiry = receipt
            .reference
            .expires_at
            .context("capture with retention must expire")?;
        store.expire_at(expiry - 1)?;
        assert!(store.existing(&capture)?.is_some());
        store.expire_at(expiry)?;
        assert!(store.existing(&capture)?.is_none());
        assert!(!store.directory.join(capture.id.as_str()).exists());
        Ok(())
    }

    #[test]
    fn restores_only_the_retained_disk_owned_by_the_matching_tenant_worker_and_manifest() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let store = Store::new(temp.path())?;
        let owner = TenantId::new("tenant/with spaces")?;
        let worker = WorkerId::new("native-a")?;
        let capture = Capture::new(&owner, &worker, &LeaseId::new("parent"), "attempt-1", "boot-a".into())?;
        let disk = temp.path().join("source");
        std::fs::write(&disk, b"seed")?;
        std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o400))?;
        let policy = ColdDiskSnapshots {
            retention_seconds: None,
            ..Default::default()
        };
        let receipt = store.publish(capture.clone(), &disk, policy)?;
        assert_eq!(store.publish(capture.clone(), &disk, policy)?, receipt);
        let metadata = store.directory.join(capture.id.as_str()).join("receipt.json");
        let mut legacy = store.read(capture.id.as_str())?.context("missing capture")?;
        legacy.format = "darwin-cold-disk-v1".into();
        legacy.receipt.reference.id = capture.id.clone();
        std::fs::remove_file(&metadata)?;
        std::fs::write(metadata, serde_json::to_vec(&legacy)?)?;
        let receipt = legacy.receipt;
        assert_eq!(store.existing(&capture)?, Some(receipt.clone()));
        let other = TenantId::new("other")?;
        let wrong_worker = WorkerId::new("native-b")?;
        let boot = temp.path().join("boot");
        for (tenant, target, compat) in [
            (&other, &worker, "boot-a"),
            (&owner, &wrong_worker, "boot-a"),
            (&owner, &worker, "boot-b"),
        ] {
            assert!(
                store
                    .restore(tenant, target, &receipt.reference, compat, &boot)
                    .is_err()
            );
            assert!(!boot.exists());
        }
        let reopened = Store::new(temp.path())?;
        reopened.restore(&owner, &worker, &receipt.reference, "boot-a", &boot)?;
        assert!(!reopened.delete(&other, &worker, &receipt.reference)?);
        assert!(reopened.delete(&owner, &worker, &receipt.reference)?);
        assert!(!reopened.delete(&owner, &worker, &receipt.reference)?);
        assert!(reopened.existing(&capture)?.is_none());
        assert_eq!(std::fs::read(boot)?, b"seed");
        let fresh = reopened.publish(capture, &disk, policy)?;
        assert_ne!(fresh.reference.id, receipt.reference.id);
        let destination = temp.path().join("next-boot");
        assert!(
            reopened
                .restore(&owner, &worker, &receipt.reference, "boot-a", &destination)
                .is_err()
        );
        assert!(!reopened.delete(&owner, &worker, &receipt.reference)?);
        reopened.restore(&owner, &worker, &fresh.reference, "boot-a", &destination)?;
        Ok(())
    }
}
