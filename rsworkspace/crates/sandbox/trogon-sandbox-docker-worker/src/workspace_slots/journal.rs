use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use trogon_sandbox_contract::{LeaseAttemptIdentity, ProviderKind, TenantId, WorkerId};
use trogon_sandbox_workspace_slots::{Commit, RepositoryId, ReservationId};

mod constants;

use constants::BINDING_FILE;

#[derive(Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub(super) owner: String,
    pub(super) worker: WorkerId,
    pub(super) daemon: String,
    pub(super) pool: PathBuf,
    pub(super) pool_device: u64,
    pub(super) pool_inode: u64,
    pub(super) tenant: TenantId,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) identity: LeaseAttemptIdentity,
    pub(super) tenant: TenantId,
    pub(super) repo: RepositoryId,
    pub(super) commit: Commit,
    pub(super) reservation: ReservationId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) containers: Option<Containers>,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Containers {
    pub(super) workload: String,
    pub(super) sidecar: Option<String>,
}

pub(super) struct Journal {
    directory: PathBuf,
    binding: Binding,
}

impl Journal {
    pub(super) fn open(state_dir: &Path, binding: Binding) -> Result<Self> {
        let directory = state_dir.join("workspace-slots");
        match fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => File::open(state_dir)?.sync_all()?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let metadata = fs::symlink_metadata(&directory)?;
        ensure!(
            metadata.is_dir()
                && metadata.uid() == fs::metadata(state_dir)?.uid()
                && metadata.permissions().mode() & 0o077 == 0,
            "Docker workspace slot journal must be a private local directory"
        );
        let file = directory.join(BINDING_FILE);
        if let Some(existing) = read_private::<Binding>(&file)? {
            ensure!(
                existing == binding,
                "Docker workspace slot journal belongs to a different worker, daemon, pool, or tenant"
            );
        } else {
            ensure!(
                fs::read_dir(&directory)?.next().is_none(),
                "Docker workspace slot journal binding is missing"
            );
            write_new(&file, &binding)?;
        }
        Ok(Self { directory, binding })
    }

    pub(super) fn reserve(
        &self,
        identity: &LeaseAttemptIdentity,
        tenant: &TenantId,
        repo: &RepositoryId,
        commit: &Commit,
    ) -> Result<Record> {
        self.validate(identity, tenant)?;
        let path = self.path(identity);
        if let Some(found) = read_private::<Record>(&path)? {
            ensure!(
                found.identity == *identity
                    && found.tenant == *tenant
                    && found.repo == *repo
                    && found.commit == *commit,
                "Docker workspace reservation does not match this attempt"
            );
            return Ok(found);
        }
        let record = Record {
            identity: identity.clone(),
            tenant: tenant.clone(),
            repo: repo.clone(),
            commit: commit.clone(),
            reservation: ReservationId::generate(),
            containers: None,
        };
        write_new(&path, &record)?;
        Ok(record)
    }

    pub(super) fn record_containers(
        &self,
        identity: &LeaseAttemptIdentity,
        tenant: &TenantId,
        containers: Containers,
    ) -> Result<()> {
        self.validate(identity, tenant)?;
        let path = self.path(identity);
        let mut record = read_private::<Record>(&path)?.context("Docker workspace reservation was not recorded")?;
        ensure!(
            record.identity == *identity && record.tenant == *tenant,
            "Docker workspace container receipt has a different assignment"
        );
        if let Some(held) = &record.containers {
            ensure!(*held == containers, "Docker workspace container receipt changed");
            return Ok(());
        }
        record.containers = Some(containers);
        write_record(&path, &record, WriteMode::Replace)
    }

    pub(super) fn records(&self) -> Result<Vec<Record>> {
        let mut records = Vec::new();
        for entry in self.directory.read_dir()? {
            let path = entry?.path();
            if path.file_name().is_some_and(|name| name == BINDING_FILE)
                || path.extension().is_none_or(|extension| extension != "json")
            {
                continue;
            }
            let record =
                read_private::<Record>(&path)?.context("Docker workspace reservation disappeared from its journal")?;
            self.validate(&record.identity, &record.tenant)?;
            ensure!(
                path == self.path(&record.identity),
                "Docker workspace reservation filename does not match its attempt"
            );
            records.push(record);
        }
        Ok(records)
    }

    pub(super) fn forget(&self, record: &Record) -> Result<()> {
        let path = self.path(&record.identity);
        if let Some(current) = read_private::<Record>(&path)? {
            ensure!(
                current == *record,
                "Docker workspace reservation changed during cleanup"
            );
            fs::remove_file(path)?;
            File::open(&self.directory)?.sync_all()?;
        }
        Ok(())
    }

    fn validate(&self, identity: &LeaseAttemptIdentity, tenant: &TenantId) -> Result<()> {
        ensure!(
            identity.provider == ProviderKind::LocalDocker
                && identity.target.worker_id == self.binding.worker
                && identity.target.epoch.is_some_and(|epoch| epoch.get() > 0)
                && *tenant == self.binding.tenant,
            "Docker workspace reservation requires the configured tenant and exact targeted assignment"
        );
        Ok(())
    }

    fn path(&self, identity: &LeaseAttemptIdentity) -> PathBuf {
        // The attempt ledger rejects reuse of an attempt ID across leases and epochs.
        let key = Sha256::digest(identity.target.attempt_id.as_str().as_bytes());
        self.directory.join(format!("{}.json", hex::encode(key)))
    }
}

fn read_private<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file() && metadata.permissions().mode() & 0o077 == 0,
        "Docker workspace slot journal entry must be a private regular file"
    );
    Ok(Some(serde_json::from_reader(File::open(path)?)?))
}

fn write_new(path: &Path, value: &impl Serialize) -> Result<()> {
    write_record(path, value, WriteMode::Create)
}

enum WriteMode {
    Create,
    Replace,
}

fn write_record(path: &Path, value: &impl Serialize, mode: WriteMode) -> Result<()> {
    let parent = path
        .parent()
        .context("Docker workspace slot journal entry has no parent")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut staged, value)?;
    staged.as_file().sync_all()?;
    match mode {
        WriteMode::Create => staged.persist_noclobber(path),
        WriteMode::Replace => staged.persist(path),
    }
    .map_err(|error| error.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests;
