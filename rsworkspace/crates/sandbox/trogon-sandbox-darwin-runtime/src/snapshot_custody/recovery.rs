use super::{Store, now};
use anyhow::{Context as _, Result, ensure};
use fs2::FileExt as _;
use serde::Serialize;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::Path;
use std::sync::{Arc, Mutex};
use trogon_sandbox_contract::{DarwinSnapshotId, LeaseId, NativeSnapshotReceipt, TenantId, WorkerId};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Delivery {
    Unknown,
}

#[derive(Serialize)]
struct CustodyEntry {
    tenant: TenantId,
    worker: WorkerId,
    lease: LeaseId,
    receipt: NativeSnapshotReceipt,
    compatibility: String,
    delivery: Delivery,
}

fn existing_private_directory(path: &Path) -> Result<()> {
    let metadata = path.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.uid() == unsafe { libc::geteuid() } && metadata.permissions().mode() & 0o077 == 0,
        "snapshot inspection requires an existing private directory"
    );
    Ok(())
}

impl Store {
    fn owned_custody_at(&self, tenant: &TenantId, worker: &WorkerId, time: u64) -> Result<Vec<CustodyEntry>> {
        let _gate = self
            .gate
            .lock()
            .map_err(|_| anyhow::anyhow!("snapshot store unavailable"))?;
        let prefix = DarwinSnapshotId::worker_prefix(worker);
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&self.directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_str().context("invalid snapshot storage name")?;
            if name.starts_with(".pending-") || !name.starts_with(&prefix) {
                continue;
            }
            ensure!(
                DarwinSnapshotId::capture_key(name, worker) == Some(name),
                "invalid snapshot storage key"
            );
            existing_private_directory(&entry.path())?;
            let metadata_path = entry.path().join("receipt.json");
            let metadata = metadata_path.symlink_metadata()?;
            ensure!(
                metadata.is_file()
                    && metadata.uid() == unsafe { libc::geteuid() }
                    && metadata.permissions().mode() & 0o077 == 0
                    && metadata.permissions().mode() & 0o222 == 0,
                "snapshot metadata must be private and immutable"
            );
            let record = self.read(name)?.context("missing snapshot metadata")?;
            if &record.capture.tenant != tenant
                || &record.capture.worker != worker
                || record.receipt.reference.is_expired_at(time)
            {
                continue;
            }
            let disk = entry.path().join("root.img").symlink_metadata()?;
            ensure!(
                disk.is_file()
                    && disk.uid() == unsafe { libc::geteuid() }
                    && disk.permissions().mode() & 0o222 == 0
                    && record.receipt.bytes == Some(disk.len()),
                "snapshot disk must be owned, immutable and match its receipt"
            );
            entries.push(CustodyEntry {
                tenant: record.capture.tenant,
                worker: record.capture.worker,
                lease: record.capture.lease,
                receipt: record.receipt,
                compatibility: record.capture.compatibility,
                delivery: Delivery::Unknown,
            });
        }
        entries.sort_by(|left, right| {
            left.receipt
                .reference
                .id
                .as_str()
                .cmp(right.receipt.reference.id.as_str())
        });
        Ok(entries)
    }
}

pub fn inspect_owned_custody(
    state_root: &Path,
    tenant: &TenantId,
    worker: &WorkerId,
    mut output: impl Write,
) -> Result<()> {
    let state = state_root.join("darwin-guests");
    existing_private_directory(&state)?;
    let lock = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(state.join("worker.lock"))?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.permissions().mode() & 0o077 == 0,
        "snapshot inspection requires an existing private worker lock"
    );
    lock.try_lock_exclusive()
        .context("a worker still owns this snapshot state")?;
    let directory = state.join("cold-snapshots");
    existing_private_directory(&directory)?;
    let store = Store {
        directory,
        gate: Arc::new(Mutex::new(Default::default())),
    };
    let entries = store.owned_custody_at(tenant, worker, now()?)?;
    serde_json::to_writer(&mut output, &entries)?;
    output.write_all(b"\n")?;
    Ok(())
}

#[cfg(test)]
mod tests;
