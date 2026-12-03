//! Tenant and worker ownership for cold Darwin disk snapshots.
use std::collections::HashMap;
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

mod publication;
pub(crate) mod recovery;
use publication::{CommitMode, Publication};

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

#[derive(Debug)]
pub(crate) struct PublicationPending;
impl std::fmt::Display for PublicationPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("snapshot publication is awaiting receipt handoff")
    }
}
impl std::error::Error for PublicationPending {}

#[derive(Clone)]
pub(crate) struct Store {
    directory: PathBuf,
    gate: Arc<Mutex<StoreState>>,
}

#[derive(Default)]
struct StoreState {
    pending: HashMap<NativeSnapshotId, NativeSnapshotRef>,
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
            gate: Arc::new(Mutex::new(StoreState::default())),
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
        let state = self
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
        if state.pending.get(&capture.id) == Some(&record.receipt.reference) {
            return Err(PublicationPending.into());
        }
        Ok(Some(record.receipt))
    }

    pub(crate) fn publish(
        &self,
        capture: Capture,
        disk: &Path,
        policy: ColdDiskSnapshots,
    ) -> Result<NativeSnapshotReceipt> {
        self.publish_inner(capture, disk, policy, CommitMode::Immediate)
            .and_then(Publication::commit)
    }

    pub(crate) fn publish_owned(
        &self,
        capture: Capture,
        disk: &Path,
        policy: ColdDiskSnapshots,
    ) -> Result<Publication> {
        self.publish_inner(capture, disk, policy, CommitMode::ReceiptHandoff)
    }

    fn publish_inner(
        &self,
        capture: Capture,
        disk: &Path,
        policy: ColdDiskSnapshots,
        mode: CommitMode,
    ) -> Result<Publication> {
        let mut state = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        if let Some(record) = self.read(capture.id.as_str())? {
            ensure!(
                record.capture == capture && !record.receipt.reference.is_expired_at(now()?),
                "snapshot conflict or expiry"
            );
            if state.pending.get(&capture.id) == Some(&record.receipt.reference) {
                return Err(PublicationPending.into());
            }
            return Ok(Publication::existing(record.receipt));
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
                capture: capture.clone(),
                receipt: receipt.clone(),
            },
        )?;
        file.sync_all()?;
        File::open(directory.path())?.sync_all()?;
        std::fs::rename(directory.path(), final_path)?;
        File::open(&self.directory)?.sync_all()?;
        match mode {
            CommitMode::Immediate => Ok(Publication::existing(receipt)),
            CommitMode::ReceiptHandoff => {
                state.pending.insert(capture.id.clone(), receipt.reference.clone());
                Ok(Publication::created(self.clone(), &capture, receipt))
            }
        }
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
mod tests;

#[cfg(test)]
mod lookup_starvation_tests;

#[cfg(test)]
mod restore_preparation_tests;
