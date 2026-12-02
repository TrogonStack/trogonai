use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::num::NonZeroU16;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use trogon_sandbox_contract::{CloneAuth, LeaseAttemptIdentity, LeaseRequest, TenantId, WorkspaceSource};
use trogon_sandbox_workspace_slots::{
    Commit, PoolConfig, RepositoryId, RepositoryRemote, Reservation, ReservationId, SHARED_OBJECTS_MOUNT_PATH,
    SlotError, SlotMountGuard, SlotPool,
};

use crate::isolation::limits::PreparedLimits;
use crate::launch::ExtraBind;
use crate::lease_launch::MaterializedWorkspace;

const CHECKOUT_FLAG: &str = "--checkout-managed-workspace";

pub(super) struct WorkspaceSlots {
    pool: SlotPool,
    config: PoolConfig,
    tenant: TenantId,
    journal: PathBuf,
    state_dir: PathBuf,
    shared_objects: bool,
}

pub struct WorkspaceSlotsConfig<'a> {
    pub pool: &'a Path,
    pub tenant: TenantId,
    pub shared_objects: bool,
}

pub(super) struct HeldWorkspace {
    path: PathBuf,
    shared_objects: Option<PathBuf>,
    _hold: SlotMountGuard,
}

impl HeldWorkspace {
    pub(super) fn materialize(&self) -> MaterializedWorkspace {
        MaterializedWorkspace {
            host_path: self.path.clone(),
            readonly: false,
            _scratch: None,
        }
    }

    pub(super) fn objects_bind(&self) -> Option<ExtraBind> {
        self.shared_objects.as_ref().map(|objects| ExtraBind {
            host_path: objects.clone(),
            sandbox_path: SHARED_OBJECTS_MOUNT_PATH.into(),
            readonly: true,
            credential_mask: false,
        })
    }
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PoolIdentity {
    root: PathBuf,
    device: u64,
    inode: u64,
}

impl PoolIdentity {
    fn read(root: &Path) -> Result<Self> {
        let meta = fs::symlink_metadata(root)?;
        ensure!(meta.is_dir(), "workspace slot pool is not a directory");
        Ok(Self {
            root: root.to_owned(),
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    fn require(&self, root: &Path) -> Result<()> {
        ensure!(
            *self == Self::read(root)?,
            "managed workspace slot pool identity changed"
        );
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    owner: LeaseAttemptIdentity,
    tenant: TenantId,
    pool: PoolIdentity,
    id: ReservationId,
    repo: RepositoryId,
    commit: Commit,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkout {
    claim: Claim,
    remote: String,
    count: NonZeroU16,
    shared_objects: bool,
}

impl WorkspaceSlots {
    pub(super) fn open(
        journal: PathBuf,
        config: Option<WorkspaceSlotsConfig<'_>>,
        workspace_root: &Path,
    ) -> Result<Option<Self>> {
        let Some(WorkspaceSlotsConfig {
            pool,
            tenant,
            shared_objects,
        }) = config
        else {
            require_no_claims(&journal).context("managed workspace recovery requires the configured slot pool")?;
            return Ok(None);
        };
        let config: PoolConfig = serde_json::from_reader(File::open(pool)?).context("read workspace pool config")?;
        let parent = journal.parent().context("workspace claim journal has no parent")?;
        fs::create_dir_all(workspace_root)?;
        let state_dir = parent.canonicalize()?;
        let scratch = workspace_root.canonicalize()?;
        let system = ["/usr"]
            .into_iter()
            .chain(crate::isolation::ROOT_SYSTEM_DIRS.iter().copied())
            .map(Path::new)
            .filter(|path| path.exists())
            .map(Path::canonicalize)
            .collect::<io::Result<Vec<_>>>()?;
        ensure!(
            system
                .iter()
                .all(|path| disjoint(path, &state_dir) && disjoint(path, &scratch)),
            "worker state and scratch workspaces must be outside guest system binds"
        );
        ensure!(
            system
                .iter()
                .chain([&state_dir, &scratch])
                .all(|path| disjoint(path, &config.root)),
            "workspace pool overlaps the worker state, its scratch workspace root, or a guest system bind"
        );
        let pool = SlotPool::open(config.clone())?;
        match fs::DirBuilder::new().mode(0o700).create(&journal) {
            Ok(()) => File::open(parent)?.sync_all()?,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let meta = fs::symlink_metadata(&journal)?;
        ensure!(
            meta.is_dir() && meta.uid() == nix::unistd::geteuid().as_raw() && meta.permissions().mode() & 0o077 == 0,
            "workspace claim journal must be private to the worker"
        );
        Ok(Some(Self {
            pool,
            config,
            tenant,
            journal,
            state_dir,
            shared_objects,
        }))
    }

    pub(super) fn check_mount(&self, workspace: &WorkspaceSource) -> Result<()> {
        if let WorkspaceSource::HostMount { path, .. } = workspace {
            let path = Path::new(path).canonicalize()?;
            ensure!(
                disjoint(&path, &self.config.root) && disjoint(&path, &self.state_dir),
                "host workspace overlaps managed slots or worker state"
            );
        }
        Ok(())
    }

    pub(super) fn match_checkout(
        &self,
        owner: &LeaseAttemptIdentity,
        request: &LeaseRequest,
    ) -> Result<Option<Checkout>> {
        let WorkspaceSource::Clone {
            url,
            sha,
            auth: CloneAuth::None(_),
            ..
        } = request.spec.workspace()
        else {
            return Ok(None);
        };
        if request.tenant != self.tenant {
            return Ok(None);
        }
        let (Ok(remote), Ok(commit)) = (url.parse::<RepositoryRemote>(), sha.parse::<Commit>()) else {
            return Ok(None);
        };
        let Some((repo, _)) = self.config.repositories.iter().find(|(_, known)| **known == remote) else {
            return Ok(None);
        };
        Ok(Some(Checkout {
            claim: Claim {
                owner: owner.clone(),
                tenant: request.tenant.clone(),
                pool: PoolIdentity::read(&self.config.root)?,
                id: ReservationId::generate(),
                repo: repo.clone(),
                commit,
            },
            remote: url.clone(),
            count: self.config.slot_count,
            shared_objects: self.shared_objects,
        }))
    }

    pub(super) async fn prepare(&self, checkout: Checkout, helper_limits: &PreparedLimits) -> Result<HeldWorkspace> {
        self.persist(&checkout.claim)?;
        let body = serde_json::to_vec(&checkout)?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .arg(CHECKOUT_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        helper_limits.install(&mut command);
        let mut child = command.spawn()?;
        let mut stdin = child.stdin.take().context("checkout helper has no request stream")?;
        stdin.write_all(&body).await?;
        drop(stdin);
        let output = child.wait_with_output().await?;
        ensure!(
            output.status.success(),
            "managed workspace checkout helper failed: {}",
            output.status
        );
        let reservation: Reservation = serde_json::from_slice(&output.stdout)?;
        ensure!(
            reservation.id == checkout.claim.id && reservation.commit == checkout.claim.commit,
            "managed workspace checkout reply differs from its claim"
        );
        ensure!(
            reservation.shared_objects.is_some() == checkout.shared_objects,
            "managed workspace helper returned an unexpected object storage mode"
        );
        if let Some(objects) = &reservation.shared_objects {
            let templates = self.config.root.join("templates");
            ensure!(
                objects.file_name().is_some_and(|name| name == "objects")
                    && objects.parent().and_then(Path::parent) == Some(templates.as_path())
                    && objects.canonicalize()? == *objects
                    && objects.is_dir(),
                "managed workspace helper returned an invalid object directory"
            );
        }
        checkout.claim.pool.require(&self.config.root)?;
        let hold = self.pool.hold_for_mount(&reservation.path, reservation.id)?;
        Ok(HeldWorkspace {
            path: reservation.path,
            shared_objects: reservation.shared_objects,
            _hold: hold,
        })
    }

    fn persist(&self, claim: &Claim) -> Result<()> {
        let record = self.path(&claim.owner);
        let mut staged = tempfile::NamedTempFile::new_in(&self.journal)?;
        serde_json::to_writer(&mut staged, claim)?;
        staged.as_file().sync_all()?;
        staged.persist_noclobber(record).map_err(|error| error.error)?;
        File::open(&self.journal)?.sync_all()?;
        Ok(())
    }

    pub(super) fn release(&self, owner: &LeaseAttemptIdentity, tenant: Option<&TenantId>) -> Result<()> {
        let path = self.path(owner);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            meta.is_file() && meta.uid() == nix::unistd::geteuid().as_raw() && meta.permissions().mode() & 0o077 == 0,
            "workspace claim must be a private regular file"
        );
        let claim: Claim = serde_json::from_reader(File::open(&path)?)?;
        ensure!(
            claim.owner == *owner && tenant == Some(&claim.tenant),
            "workspace claim belongs to another assignment"
        );
        claim.pool.require(&self.config.root)?;
        match self.pool.release(claim.id) {
            Ok(()) | Err(SlotError::ReservationNotFound) => {}
            Err(error) => return Err(error.into()),
        }
        fs::remove_file(&path)?;
        File::open(&self.journal)?.sync_all()?;
        Ok(())
    }

    fn path(&self, owner: &LeaseAttemptIdentity) -> PathBuf {
        self.journal.join(format!("{}.json", owner.target.attempt_id))
    }

    pub(super) fn require_unclaimed(&self, owner: &LeaseAttemptIdentity) -> Result<()> {
        match fs::symlink_metadata(self.path(owner)) {
            Ok(_) => anyhow::bail!("workspace claim has no recorded process authority"),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub(super) fn require_drained(&self) -> Result<()> {
        require_no_claims(&self.journal)
    }
}

fn require_no_claims(journal: &Path) -> Result<()> {
    let entries = match journal.read_dir() {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        ensure!(
            entry?.path().extension().is_none_or(|extension| extension != "json"),
            "a managed workspace claim has no confirmed cleanup"
        );
    }
    Ok(())
}

fn disjoint(left: &Path, right: &Path) -> bool {
    !left.starts_with(right) && !right.starts_with(left)
}

pub fn run_checkout_helper(argv: &[OsString]) -> Result<bool> {
    if argv.get(1).is_none_or(|flag| flag != CHECKOUT_FLAG) {
        return Ok(false);
    }
    let checkout: Checkout = serde_json::from_reader(io::stdin().lock())?;
    let claim = checkout.claim;
    claim.pool.require(&claim.pool.root)?;
    let remote = checkout.remote.parse::<RepositoryRemote>()?;
    let config = PoolConfig {
        root: claim.pool.root,
        slot_count: checkout.count,
        repositories: BTreeMap::from([(claim.repo.clone(), remote)]),
        prepare_git_index: false,
    };
    let pool = SlotPool::open(config)?;
    let reservation = if checkout.shared_objects {
        pool.acquire_clone_with_shared_objects(claim.id, &claim.repo, &claim.commit)?
    } else {
        pool.acquire_clone_with_id(claim.id, &claim.repo, &claim.commit)?
    };
    serde_json::to_writer(io::stdout().lock(), &reservation)?;
    Ok(true)
}

#[cfg(test)]
mod tests;
