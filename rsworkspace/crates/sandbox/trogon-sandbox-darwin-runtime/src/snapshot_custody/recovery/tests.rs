use super::inspect_owned_custody;
use crate::snapshot_custody::{Capture, ColdDiskSnapshots, Record, Store, private_dir};
use anyhow::{Context as _, Result};
use fs2::FileExt as _;
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _, symlink};
use std::path::{Path, PathBuf};
use trogon_sandbox_contract::{
    DarwinSnapshotId, LeaseId, NativeSnapshotId, NativeSnapshotReceipt, NativeSnapshotRef, ProviderKind, TenantId,
    WorkerId,
};

struct Fixture {
    root: tempfile::TempDir,
    store: Store,
    tenant: TenantId,
    worker: WorkerId,
}

impl Fixture {
    fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let state = root.path().join("darwin-guests");
        private_dir(&state)?;
        OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(state.join("worker.lock"))?;
        let store = Store::new(&state)?;
        Ok(Self {
            root,
            store,
            tenant: TenantId::new("owner")?,
            worker: WorkerId::new("native-a")?,
        })
    }

    fn capture(
        &self,
        tenant: &TenantId,
        worker: &WorkerId,
        name: &str,
        generation: char,
        expires_at: Option<u64>,
    ) -> Result<NativeSnapshotReceipt> {
        let capture = Capture::new(tenant, worker, &LeaseId::new("parent"), name, "boot-a".into())?;
        let directory = self.store.directory.join(capture.id.as_str());
        private_dir(&directory)?;
        let disk = directory.join("root.img");
        if !disk.exists() {
            fs::write(&disk, b"disk")?;
            fs::set_permissions(&disk, fs::Permissions::from_mode(0o400))?;
        }
        let receipt = NativeSnapshotReceipt {
            reference: NativeSnapshotRef {
                provider: ProviderKind::DarwinVm,
                id: NativeSnapshotId::new(format!("{}.{}", capture.id.as_str(), generation.to_string().repeat(24)))?,
                expires_at,
            },
            bytes: Some(4),
        };
        let metadata = directory.join("receipt.json");
        if metadata.exists() {
            fs::remove_file(&metadata)?;
        }
        fs::write(
            &metadata,
            serde_json::to_vec(&Record {
                format: "darwin-cold-disk-v2".into(),
                capture,
                receipt: receipt.clone(),
            })?,
        )?;
        fs::set_permissions(metadata, fs::Permissions::from_mode(0o400))?;
        Ok(receipt)
    }

    fn report(&self, tenant: &TenantId, worker: &WorkerId) -> Result<serde_json::Value> {
        let mut output = Vec::new();
        inspect_owned_custody(self.root.path(), tenant, worker, &mut output)?;
        Ok(serde_json::from_slice(&output)?)
    }

    fn snapshot_path(&self, reference: &NativeSnapshotRef) -> Result<PathBuf> {
        let key = DarwinSnapshotId::capture_key(reference.id.as_str(), &self.worker).context("capture key")?;
        Ok(self.store.directory.join(key))
    }
}

#[derive(Debug, Eq, PartialEq)]
struct Entry {
    device: u64,
    inode: u64,
    owner: u32,
    mode: u32,
    bytes: u64,
    modified_seconds: i64,
    modified_nanos: i64,
    content: Option<Vec<u8>>,
}

fn tree(root: &Path) -> Result<BTreeMap<PathBuf, Entry>> {
    fn visit(root: &Path, path: &Path, entries: &mut BTreeMap<PathBuf, Entry>) -> Result<()> {
        let metadata = path.symlink_metadata()?;
        entries.insert(
            path.strip_prefix(root)?.to_owned(),
            Entry {
                device: metadata.dev(),
                inode: metadata.ino(),
                owner: metadata.uid(),
                mode: metadata.mode(),
                bytes: metadata.len(),
                modified_seconds: metadata.mtime(),
                modified_nanos: metadata.mtime_nsec(),
                content: metadata.is_file().then(|| fs::read(path)).transpose()?,
            },
        );
        if metadata.is_dir() {
            for entry in fs::read_dir(path)? {
                visit(root, &entry?.path(), entries)?;
            }
        }
        Ok(())
    }
    let mut entries = BTreeMap::new();
    visit(root, root, &mut entries)?;
    Ok(entries)
}

#[test]
fn reopened_custody_lists_only_exact_tenant_worker_and_full_current_generation() -> Result<()> {
    let fixture = Fixture::new()?;
    let stale = fixture.capture(&fixture.tenant, &fixture.worker, "capture", '1', None)?;
    let current = fixture.capture(&fixture.tenant, &fixture.worker, "capture", '2', None)?;
    fixture.capture(&TenantId::new("other")?, &fixture.worker, "foreign-tenant", '3', None)?;
    fixture.capture(
        &fixture.tenant,
        &WorkerId::new("native-b")?,
        "foreign-worker",
        '4',
        None,
    )?;
    let root = fixture.root.path().to_owned();
    let tenant = fixture.tenant.clone();
    let worker = fixture.worker.clone();
    drop(fixture.store);
    let mut output = Vec::new();
    inspect_owned_custody(&root, &tenant, &worker, &mut output)?;
    let entries: serde_json::Value = serde_json::from_slice(&output)?;
    let entries = entries.as_array().context("array report")?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["tenant"], tenant.as_str());
    assert_eq!(entries[0]["worker"], worker.as_str());
    assert_eq!(entries[0]["lease"], "parent");
    assert_eq!(entries[0]["compatibility"], "boot-a");
    assert_eq!(entries[0]["delivery"], "unknown");
    assert_eq!(entries[0]["receipt"], serde_json::to_value(&current)?);
    assert_ne!(current.reference.id, stale.reference.id);
    assert!(!String::from_utf8(output)?.contains(stale.reference.id.as_str()));
    Ok(())
}

#[test]
fn legacy_custody_keeps_its_original_receipt_and_unknown_delivery() -> Result<()> {
    let fixture = Fixture::new()?;
    let current = fixture.capture(&fixture.tenant, &fixture.worker, "capture", '1', None)?;
    let directory = fixture.snapshot_path(&current.reference)?;
    let metadata = directory.join("receipt.json");
    let mut record: Record = serde_json::from_slice(&fs::read(&metadata)?)?;
    record.format = "darwin-cold-disk-v1".into();
    record.receipt.reference.id = record.capture.id.clone();
    fs::remove_file(&metadata)?;
    fs::write(&metadata, serde_json::to_vec(&record)?)?;
    fs::set_permissions(&metadata, fs::Permissions::from_mode(0o400))?;
    let before = tree(fixture.root.path())?;
    let report = fixture.report(&fixture.tenant, &fixture.worker)?;
    assert_eq!(report[0]["receipt"], serde_json::to_value(&record.receipt)?);
    assert_eq!(report[0]["delivery"], "unknown");
    assert_eq!(tree(fixture.root.path())?, before);
    Ok(())
}

#[test]
fn publisher_readonly_disk_is_inspectable_with_its_exact_receipt() -> Result<()> {
    let fixture = Fixture::new()?;
    let source = fixture.root.path().join("readonly-source.img");
    fs::write(&source, b"published disk")?;
    fs::set_permissions(&source, fs::Permissions::from_mode(0o444))?;
    let capture = Capture::new(
        &fixture.tenant,
        &fixture.worker,
        &LeaseId::new("published-parent"),
        "published",
        "published-boot".into(),
    )?;
    let receipt = fixture.store.publish(capture, &source, ColdDiskSnapshots::default())?;
    let disk = fixture.snapshot_path(&receipt.reference)?.join("root.img");
    assert_eq!(disk.metadata()?.ino(), source.metadata()?.ino());
    assert_eq!(disk.metadata()?.permissions().mode() & 0o777, 0o444);
    let restored = fixture.root.path().join("restored.img");
    fixture.store.restore(
        &fixture.tenant,
        &fixture.worker,
        &receipt.reference,
        "published-boot",
        &restored,
    )?;
    assert_eq!(restored.metadata()?.ino(), disk.metadata()?.ino());
    let before = tree(fixture.root.path())?;
    let report = fixture.report(&fixture.tenant, &fixture.worker)?;
    let entries = report.as_array().context("array")?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].as_object().context("object")?.len(), 6);
    assert_eq!(entries[0]["receipt"], serde_json::to_value(&receipt)?);
    assert_eq!(entries[0]["lease"], "published-parent");
    assert_eq!(entries[0]["compatibility"], "published-boot");
    assert_eq!(entries[0]["delivery"], "unknown");
    assert_eq!(tree(fixture.root.path())?, before);
    Ok(())
}

#[test]
fn inspection_filters_expiry_and_preserves_pending_files_contents_and_mtimes() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.capture(&fixture.tenant, &fixture.worker, "active", '1', None)?;
    let expired = fixture.capture(&fixture.tenant, &fixture.worker, "expired", '2', Some(1))?;
    let pending = fixture.store.directory.join(".pending-retained");
    private_dir(&pending)?;
    fs::write(pending.join("partial"), b"synthetic pending")?;
    let before = tree(fixture.root.path())?;
    let report = fixture.report(&fixture.tenant, &fixture.worker)?;
    assert_eq!(report.as_array().context("array")?.len(), 1);
    assert!(!report.to_string().contains(expired.reference.id.as_str()));
    assert_eq!(tree(fixture.root.path())?, before);
    Ok(())
}

#[test]
fn inspection_requires_the_existing_worker_lock_and_never_creates_state() -> Result<()> {
    let empty = tempfile::tempdir()?;
    let tenant = TenantId::new("owner")?;
    let worker = WorkerId::new("native-a")?;
    assert!(inspect_owned_custody(empty.path(), &tenant, &worker, Vec::new()).is_err());
    assert!(fs::read_dir(empty.path())?.next().is_none());
    let fixture = Fixture::new()?;
    let lock = fixture.root.path().join("darwin-guests/worker.lock");
    fs::remove_file(&lock)?;
    let before = tree(fixture.root.path())?;
    assert!(fixture.report(&fixture.tenant, &fixture.worker).is_err());
    assert_eq!(tree(fixture.root.path())?, before);
    assert!(!lock.exists());
    Ok(())
}

#[test]
fn inspection_refuses_a_live_worker_without_mutation_or_output() -> Result<()> {
    let fixture = Fixture::new()?;
    let lock = File::open(fixture.root.path().join("darwin-guests/worker.lock"))?;
    lock.try_lock_exclusive()?;
    let before = tree(fixture.root.path())?;
    let mut output = Vec::new();
    assert!(inspect_owned_custody(fixture.root.path(), &fixture.tenant, &fixture.worker, &mut output).is_err());
    assert!(output.is_empty());
    assert_eq!(tree(fixture.root.path())?, before);
    Ok(())
}

#[test]
fn inspection_rejects_symlinked_lock_and_nonprivate_storage_without_mutation() -> Result<()> {
    enum Failure {
        LockSymlink,
        PublicLock,
        PublicState,
        PublicSnapshots,
        MissingSnapshots,
    }
    for failure in [
        Failure::LockSymlink,
        Failure::PublicLock,
        Failure::PublicState,
        Failure::PublicSnapshots,
        Failure::MissingSnapshots,
    ] {
        let fixture = Fixture::new()?;
        let state = fixture.root.path().join("darwin-guests");
        let lock = state.join("worker.lock");
        match failure {
            Failure::LockSymlink => {
                let target = fixture.root.path().join("lock-target");
                fs::rename(&lock, &target)?;
                symlink(target, &lock)?;
            }
            Failure::PublicLock => fs::set_permissions(&lock, fs::Permissions::from_mode(0o644))?,
            Failure::PublicState => fs::set_permissions(&state, fs::Permissions::from_mode(0o755))?,
            Failure::PublicSnapshots => {
                fs::set_permissions(&fixture.store.directory, fs::Permissions::from_mode(0o755))?;
            }
            Failure::MissingSnapshots => fs::remove_dir(&fixture.store.directory)?,
        }
        let before = tree(fixture.root.path())?;
        let mut output = Vec::new();
        assert!(inspect_owned_custody(fixture.root.path(), &fixture.tenant, &fixture.worker, &mut output).is_err());
        assert!(output.is_empty());
        assert_eq!(tree(fixture.root.path())?, before);
    }
    Ok(())
}

#[test]
fn corrupt_owned_receipts_and_broken_immutable_blobs_are_never_reported() -> Result<()> {
    enum Failure {
        CorruptMetadata,
        MetadataSymlink,
        WritableMetadata,
        MissingDisk,
        DiskLength,
        WritableDisk,
        DiskSymlink,
    }
    for failure in [
        Failure::CorruptMetadata,
        Failure::MetadataSymlink,
        Failure::WritableMetadata,
        Failure::MissingDisk,
        Failure::DiskLength,
        Failure::WritableDisk,
        Failure::DiskSymlink,
    ] {
        let fixture = Fixture::new()?;
        let receipt = fixture.capture(&fixture.tenant, &fixture.worker, "capture", '1', None)?;
        let directory = fixture.snapshot_path(&receipt.reference)?;
        let disk = directory.join("root.img");
        match failure {
            Failure::CorruptMetadata => {
                let metadata = directory.join("receipt.json");
                fs::remove_file(&metadata)?;
                fs::write(&metadata, b"{")?;
                fs::set_permissions(metadata, fs::Permissions::from_mode(0o400))?;
            }
            Failure::MetadataSymlink => {
                let metadata = directory.join("receipt.json");
                fs::remove_file(&metadata)?;
                symlink(fixture.root.path().join("darwin-guests/worker.lock"), metadata)?;
            }
            Failure::WritableMetadata => {
                fs::set_permissions(directory.join("receipt.json"), fs::Permissions::from_mode(0o600))?;
            }
            Failure::MissingDisk => fs::remove_file(&disk)?,
            Failure::DiskLength => {
                fs::set_permissions(&disk, fs::Permissions::from_mode(0o600))?;
                fs::write(&disk, b"unexpected length")?;
                fs::set_permissions(&disk, fs::Permissions::from_mode(0o400))?;
            }
            Failure::WritableDisk => fs::set_permissions(&disk, fs::Permissions::from_mode(0o600))?,
            Failure::DiskSymlink => {
                fs::remove_file(&disk)?;
                symlink(fixture.root.path().join("darwin-guests/worker.lock"), &disk)?;
            }
        }
        let before = tree(fixture.root.path())?;
        let mut output = Vec::new();
        assert!(inspect_owned_custody(fixture.root.path(), &fixture.tenant, &fixture.worker, &mut output).is_err());
        assert!(output.is_empty());
        assert_eq!(tree(fixture.root.path())?, before);
    }
    Ok(())
}
